// Private direct bulk worker. Only this worker calls the Rust relay.
// A diagnostic ping never grants the PC a streaming session.
#include <switch.h>
#include <stdatomic.h>
#include <stdlib.h>
#include "bulk.h"

#define CHECK(call) do { Result rc_ = (call); if (R_FAILED(rc_)) { \
    atomic_store(&failed, __LINE__); return rc_; } } while (0)

static UsbDsInterface *iface;
static UsbDsEndpoint *input, *output;
static u8 rx[LOAD_SIZE] __attribute__((aligned(4096)));
// Only for diagnostic loads above 16 KiB. Freed after a completed receive,
// never while one is posted. An interrupted test keeps it for the next session.
static u8 *large;
extern size_t artemis_link_exchange(const u8 *bytes, size_t length, u8 *reply);
extern void artemis_link_reset(void);
static u8 tx[LOAD_SIZE] __attribute__((aligned(4096)));
static u8 ctrl[4096] __attribute__((aligned(4096)));
static UEvent stop;
#include "worker.inc"
static bool draining;
static atomic_uint state, received, sent, invalid, error, failed, stopped;
static atomic_uint setup, setup_index, setups, winusb_sent, winusb_error;

// Driver setup failures are reported but never end the USB session.
#define TRY(call) do { Result rc_ = (call); if (R_FAILED(rc_)) return rc_; } while (0)
#define BAD_TRANSFER MAKERESULT(Module_Libnx, LibnxError_BadInput)
#include "stage.inc"
#include "winusb.inc"

static Result configure(void) {
    CHECK(usbDsClearDeviceData());
    u8 lang, maker, product;
    const u16 english = 0x409;
    CHECK(usbDsAddUsbLanguageStringDescriptor(&lang, &english, 1));
    CHECK(usbDsAddUsbStringDescriptor(&maker, "9SpeedRoll"));
    CHECK(usbDsAddUsbStringDescriptor(&product, "AriaNX Bulk Probe"));
    CHECK(usbDsRegisterInterfaceEx(&iface, 0));
    for (UsbDeviceSpeed speed = UsbDeviceSpeed_Full; speed <= UsbDeviceSpeed_Super; ++speed) {
        bool ss = speed == UsbDeviceSpeed_Super;
        struct usb_device_descriptor dev = {
            18, 1, ss ? 0x300 : 0x210, 0, 0, 0, ss ? 9 : 64,
            PROBE_VID, PROBE_PID, 0x101, maker, product, 0, 1};
        CHECK(usbDsSetUsbDeviceDescriptor(speed, &dev));
        u8 descriptors[35];
        size_t len = bulk_descriptors(descriptors, ss ? 1024 : speed == UsbDeviceSpeed_High ? 512 : 64);
        CHECK(usbDsInterface_AppendConfigurationData(iface, speed, descriptors, len));
    }
    u8 bos[BOS_SIZE];
    Result rc = usbDsSetBinaryObjectStore(bos, bulk_bos(bos, true));
    if (R_FAILED(rc)) {
        // Keep Aria Link working on PCs that already have the driver.
        atomic_store(&winusb_error, rc);
        CHECK(usbDsSetBinaryObjectStore(bos, bulk_bos(bos, false)));
    }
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
    u32 id = 0, reply_size = 0, post = LOAD_SIZE;
    bool linked = false;
    u8 *data = rx;
    for (;;) {
        UsbState current;
        CHECK(usbDsGetState(&current));
        atomic_store(&state, current);
        if (current == UsbState_Configured) {
            configured = true;
            if (!pending) {
                data = post > LOAD_SIZE ? large : rx;
                eventClear(&output->CompletionEvent);
                CHECK(usbDsEndpoint_PostBufferAsync(output, data, post, &id));
                pending = output;
            }
        } else if (configured && current != UsbState_Suspended) {
            return 0;
        }
        s32 which;
        if (pending) {
            Result rc = waitMulti(&which, linked ? 2000000000ULL : UINT64_MAX,
                waiterForUEvent(&stop), waiterForEvent(change),
                waiterForEvent(&iface->SetupEvent), waiterForEvent(&pending->CompletionEvent));
            if (R_VALUE(rc) == KERNELRESULT(TimedOut)) {
                // Aria Link closed or paused with the cable still present.
                // Keep an outstanding OUT read for a fresh handshake.
                artemis_link_reset();
                linked = false;
                if (pending == input) return rc;
                continue;
            }
            CHECK(rc);
        } else {
            CHECK(waitMulti(&which, UINT64_MAX, waiterForUEvent(&stop), waiterForEvent(change),
                waiterForEvent(&iface->SetupEvent)));
        }
        if (!which) return 0;
        if (which == 1) {
            eventClear(change);
            continue;
        }
        if (which == 2) {
            Result rc = winusb_control(iface);
            if (R_FAILED(rc)) atomic_store(&winusb_error, rc);
            continue;
        }
        UsbDsReportData reports;
        u32 actual;
        eventClear(&pending->CompletionEvent);
        CHECK(usbDsEndpoint_GetReportData(pending, &reports));
        CHECK(usbDsParseReportData(&reports, id, NULL, &actual));
        if (pending == input) {
            if (actual != reply_size)
                CHECK(MAKERESULT(Module_Libnx, LibnxError_BadInput));
            atomic_fetch_add(&sent, 1);
            pending = NULL;
        } else {
            atomic_fetch_add(&received, 1);
            reply_size = 0;
            if (actual <= LOAD_SIZE && actual >= 8 && !memcmp(data, "ARIALNK1", 8)) {
                post = LOAD_SIZE;
                reply_size = artemis_link_exchange(data, actual, tx);
                linked = reply_size != 0;
            } else if (!linked && bulk_reply(data, actual, tx, &post)) {
                reply_size = PING_SIZE;
            }
            // This receive has completed and its bytes are no longer needed.
            if (post == LOAD_SIZE) {
                free(large);
                large = NULL;
            } else if (!large && !(large = aligned_alloc(4096, LOAD_MAX))) {
                post = LOAD_SIZE;
                reply_size = 0;
            }
            if (!reply_size || reply_size > sizeof tx) {
                atomic_fetch_add(&invalid, 1);
                pending = NULL;
                continue;
            }
            eventClear(&input->CompletionEvent);
            CHECK(usbDsEndpoint_PostBufferAsync(input, tx, reply_size, &id));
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
            artemis_link_reset();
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
    // Reopening the page while connected controls the current session.
    if (running && !atomic_load(&stopped) && !draining) return;
    draining = !reap_usb_worker(0);
    if (draining) return;
    state = received = sent = invalid = error = failed = stopped = 0;
    setup = setup_index = setups = winusb_sent = winusb_error = 0;
    ueventCreate(&stop, false);
    Result rc = threadCreate(&thread, worker, NULL, NULL, 0x20000, 0x2c, -2);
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
                              setups, winusb_sent, setup, setup_index, winusb_error, 0, stopped, 1};
    memcpy(values, snapshot, sizeof snapshot);
}
