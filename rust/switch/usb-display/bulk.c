// Private diagnostic only. No Ethernet, host commands or streaming.
#include <switch.h>
#include <stdatomic.h>
#include "bulk.h"

#define CHECK(call) do { Result rc_ = (call); if (R_FAILED(rc_)) { \
    atomic_store(&failed, __LINE__); return rc_; } } while (0)

static UsbDsEndpoint *input, *output;
static u8 rx[LOAD_SIZE] __attribute__((aligned(4096)));
static u8 tx[4096] __attribute__((aligned(4096)));
static UEvent stop;
#include "worker.inc"
static bool draining;
static atomic_uint state, received, sent, invalid, error, failed, stopped;

static Result configure(void) {
    CHECK(usbDsClearDeviceData());
    u8 lang, maker, product;
    const u16 english = 0x409;
    CHECK(usbDsAddUsbLanguageStringDescriptor(&lang, &english, 1));
    CHECK(usbDsAddUsbStringDescriptor(&maker, "9SpeedRoll"));
    CHECK(usbDsAddUsbStringDescriptor(&product, "AriaNX Bulk Probe"));
    UsbDsInterface *iface;
    CHECK(usbDsRegisterInterfaceEx(&iface, 0));
    for (UsbDeviceSpeed speed = UsbDeviceSpeed_Full; speed <= UsbDeviceSpeed_Super; ++speed) {
        bool ss = speed == UsbDeviceSpeed_Super;
        struct usb_device_descriptor dev = {
            18, 1, ss ? 0x300 : 0x210, 0, 0, 0, ss ? 9 : 64,
            PROBE_VID, PROBE_PID, 0x100, maker, product, 0, 1};
        CHECK(usbDsSetUsbDeviceDescriptor(speed, &dev));
        u8 descriptors[35];
        size_t len = bulk_descriptors(descriptors, ss ? 1024 : speed == UsbDeviceSpeed_High ? 512 : 64);
        CHECK(usbDsInterface_AppendConfigurationData(iface, speed, descriptors, len));
    }
    const u8 bos[] = {5, 15, 22, 0, 2, 7, 16, 2, 2, 0, 0, 0, 10, 16, 3, 0, 14, 0, 1, 10, 0, 0};
    CHECK(usbDsSetBinaryObjectStore(bos, sizeof bos));
    CHECK(usbDsInterface_RegisterEndpoint(iface, &output, BULK_OUT));
    CHECK(usbDsInterface_RegisterEndpoint(iface, &input, BULK_IN));
    CHECK(usbDsInterface_EnableInterface(iface));
    CHECK(usbDsEnable());
    return 0;
}

static Result serve(void) {
    Event *change = usbDsGetStateChangeEvent();
    UsbDsEndpoint *pending = NULL;
    bool configured = false;
    u32 id = 0;
    for (;;) {
        UsbState current;
        CHECK(usbDsGetState(&current));
        atomic_store(&state, current);
        if (current == UsbState_Configured) {
            configured = true;
            if (!pending) {
                eventClear(&output->CompletionEvent);
                CHECK(usbDsEndpoint_PostBufferAsync(output, rx, sizeof rx, &id));
                pending = output;
            }
        } else if (configured && current != UsbState_Suspended) {
            return 0;
        }
        s32 which;
        if (pending) {
            CHECK(waitMulti(&which, UINT64_MAX, waiterForUEvent(&stop), waiterForEvent(change),
                            waiterForEvent(&pending->CompletionEvent)));
        } else {
            CHECK(waitMulti(&which, UINT64_MAX, waiterForUEvent(&stop), waiterForEvent(change)));
        }
        if (!which) return 0;
        if (which == 1) {
            eventClear(change);
            continue;
        }
        UsbDsReportData reports;
        u32 actual;
        eventClear(&pending->CompletionEvent);
        CHECK(usbDsEndpoint_GetReportData(pending, &reports));
        CHECK(usbDsParseReportData(&reports, id, NULL, &actual));
        if (pending == input) {
            if (actual != PING_SIZE)
                CHECK(MAKERESULT(Module_Libnx, LibnxError_BadInput));
            atomic_fetch_add(&sent, 1);
            pending = NULL;
        } else {
            atomic_fetch_add(&received, 1);
            if (!bulk_reply(rx, actual, tx)) {
                atomic_fetch_add(&invalid, 1);
                pending = NULL;
                continue;
            }
            eventClear(&input->CompletionEvent);
            CHECK(usbDsEndpoint_PostBufferAsync(input, tx, PING_SIZE, &id));
            pending = input;
        }
    }
}

static void worker(void *arg) {
    (void)arg;
    Result rc = usbDsInitialize();
    if (R_SUCCEEDED(rc)) {
        rc = configure();
        if (R_SUCCEEDED(rc)) {
            rc = serve();
            atomic_store(&error, rc);
            atomic_store(&stopped, 1);
            usbDsEndpoint_Cancel(output);
            usbDsEndpoint_Cancel(input);
            usbDsDisable();
        }
        usbDsExit();
    }
    atomic_store(&error, rc);
    atomic_store(&stopped, 1);
}

void artemis_usb_start(void) {
    draining = !reap_usb_worker(0);
    if (draining) return;
    state = received = sent = invalid = error = failed = stopped = 0;
    ueventCreate(&stop, false);
    Result rc = threadCreate(&thread, worker, NULL, NULL, 0x8000, 0x2c, -2);
    if (R_SUCCEEDED(rc)) {
        rc = threadStart(&thread);
        if (R_FAILED(rc)) threadClose(&thread);
    }
    if (R_FAILED(rc)) atomic_store(&error, rc);
    else running = true;
}

void artemis_usb_status(u32 values[16]) {
    if (draining) {
        memset(values, 0, 16 * sizeof(*values));
        values[14] = reap_usb_worker(0) ? 1 : 2;
        values[15] = 1;
        return;
    }
    const u32 snapshot[16] = {state, 0, received, sent, invalid, 0, error, failed,
                              0, 0, 0, 0, 0, 0, stopped, 1};
    memcpy(values, snapshot, sizeof snapshot);
}
