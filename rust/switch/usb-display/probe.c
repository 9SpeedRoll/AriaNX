// Independent probe. Design reference only, no Sphaira or libhaze code:
// NaGaa95/sphaira 05251114 sphaira/source/usb/usbds.cpp and
// sphaira/source/ui/menus/usb_menu.cpp: register before enable, stop before exit.
// This process owns no MTP session and must not stop another application's MTP.
#include <switch.h>
#include <stdatomic.h>
#include <stdio.h>
#include "ncm.h"

#define TRY(call)                                                                                  \
    do {                                                                                           \
        Result result_ = (call);                                                                   \
        if (R_FAILED(result_)) {                                                                   \
            if (!atomic_load(&failed_line)) atomic_store(&failed_line, __LINE__);                  \
            return result_;                                                                        \
        }                                                                                          \
    } while (0)
#define BAD_TRANSFER MAKERESULT(Module_Libnx, LibnxError_BadInput)
#define DMA __attribute__((aligned(4096)))
static u8 rx[NTB_SIZE] DMA, tx[4096] DMA, ctrl[4096] DMA, note[4096] DMA;
static UsbDsInterface *comm, *data;
static UsbDsEndpoint *in, *out, *notify;
static UEvent stop;
static atomic_uint state, setup, received, sent, bad, port, error, failed_line, leased, negotiated;
static atomic_uint setup_index, setup_value, status_failures;
static atomic_uint resets, stopped;
static Link link_state;
static u32 input_size;
static u16 sequence;
static u8 alt;
static bool announce;
static Result tx_error;

static Result configure(void) {
    TRY(usbDsClearDeviceData());
    u8 lang, maker, product, mac;
    const u16 english = 0x409;
    TRY(usbDsAddUsbLanguageStringDescriptor(&lang, &english, 1));
    TRY(usbDsAddUsbStringDescriptor(&maker, "9SpeedRoll"));
    TRY(usbDsAddUsbStringDescriptor(&product, "AriaNX USB Display Probe"));
    TRY(usbDsAddUsbStringDescriptor(&mac, "020000000002"));
    TRY(usbDsRegisterInterfaceEx(&comm, 0));
    TRY(usbDsRegisterInterfaceEx(&data, 1));
    for (UsbDeviceSpeed speed = UsbDeviceSpeed_Full; speed <= UsbDeviceSpeed_Super; speed++) {
        bool ss = speed == UsbDeviceSpeed_Super;
        struct usb_device_descriptor dev = {
            18,          1,         ss ? 0x300 : 0x210, 0xef,  2,     1,
            ss ? 9 : 64, PROBE_VID, PROBE_PID,          0x100, maker, product,
            0,           1};
        TRY(usbDsSetUsbDeviceDescriptor(speed, &dev));
        u8 desc[64];
        size_t n = control_descriptors(desc, mac, ss);
        TRY(usbDsInterface_AppendConfigurationData(comm, speed, desc, n));
        n = data_descriptors(desc, ss ? 1024 : speed == UsbDeviceSpeed_High ? 512 : 64);
        TRY(usbDsInterface_AppendConfigurationData(data, speed, desc, n));
    }
    const u8 bos[] = {5, 15, 22, 0, 2, 7, 16, 2, 2, 0, 0, 0, 10, 16, 3, 0, 14, 0, 1, 10, 0, 0};
    TRY(usbDsSetBinaryObjectStore(bos, sizeof bos));
    TRY(usbDsInterface_RegisterEndpoint(comm, &notify, 0x81));
    TRY(usbDsInterface_RegisterEndpoint(data, &out, 2));
    TRY(usbDsInterface_RegisterEndpoint(data, &in, 0x82));
    TRY(usbDsEndpoint_SetZlt(in, true));
    TRY(usbDsInterface_EnableInterface(comm));
    TRY(usbDsInterface_EnableInterface(data));
    return usbDsEnable();
}

#include "control.inc"

static Result complete(UsbDsEndpoint *ep, u32 id, u32 *actual) {
    eventClear(&ep->CompletionEvent);
    UsbDsReportData reports;
    TRY(usbDsEndpoint_GetReportData(ep, &reports));
    return usbDsParseReportData(&reports, id, NULL, actual);
}

static Result transmit(size_t size) {
    u32 id, actual;
    TRY(usbDsEndpoint_PostBufferAsync(in, tx, size, &id));
    TRY(eventWait(&in->CompletionEvent, 250000000));
    TRY(complete(in, id, &actual));
    if (actual != size)
        return BAD_TRANSFER;
    atomic_fetch_add(&sent, 1);
    return 0;
}

static u64 seconds(void) { return armGetSystemTick() / armGetSystemTickFreq(); }

static bool frame(const u8 *p, size_t n) {
    size_t len = reply_frame(&link_state, seconds(), p, n, tx + 30);
    if (len)
        tx_error = transmit(write_ntb(tx, len, sequence++));
    return R_SUCCEEDED(tx_error);
}

static Result serve(void) {
    u32 read_id = 0, note_id = 0;
    bool reading = false, notifying = false, connection = false, configured = false;
    input_size = NTB_SIZE;
    for (;;) {
        UsbState current;
        TRY(usbDsGetState(&current));
        atomic_store(&state, current);
        if (current == UsbState_Configured) {
            configured = true;
            // Windows may set the NTB size while the data interface is idle.
            if (!reading && alt) {
                TRY(usbDsEndpoint_PostBufferAsync(out, rx, sizeof rx, &read_id));
                reading = true;
            }
            if (alt && !notifying && (announce || connection)) {
                // Speed change followed by NETWORK_CONNECTION. Never wait for
                // an interrupt read while the host still needs EP0 requests.
                const u8 speed[] = {0xa1, 0x2a, 0, 0, 0, 0, 8, 0, 0, 225, 245, 5, 0, 225, 245, 5};
                const u8 up[] = {0xa1, 0, 1, 0, 0, 0, 0, 0};
                size_t len = connection ? sizeof up : sizeof speed;
                memcpy(note, connection ? up : speed, len);
                TRY(usbDsEndpoint_PostBufferAsync(notify, note, len, &note_id));
                notifying = true;
                connection = !connection;
                announce = false;
            }
        } else if (configured && current != UsbState_Suspended) {
            // Default/Address are enumeration states. Disabling the device
            // here creates a second disconnect during the host's bus reset.
            if (current != UsbState_Default && current != UsbState_Address)
                return 0;
            if (!resume_after_reset(atomic_fetch_add(&resets, 1) + 1, reading, notifying))
                return 0;
            configured = connection = announce = false;
            sequence = alt = 0;
            input_size = NTB_SIZE;
            link_state = (Link){0};
            atomic_store(&negotiated, 0);
        }
        expire_link(&link_state, seconds());
        atomic_store(&leased, link_state.lease_until != 0);
        atomic_store(&port, link_state.candidate_port);
        s32 which;
        Event *changed = usbDsGetStateChangeEvent();
        u64 timeout = UINT64_MAX;
        if (link_state.lease_until) {
            u64 now = seconds();
            timeout =
                now >= link_state.lease_until ? 0 : (link_state.lease_until - now) * 1000000000ULL;
        }
        Result rc = waitMulti(&which, timeout, waiterForUEvent(&stop), waiterForEvent(changed),
                              waiterForEvent(&comm->SetupEvent), waiterForEvent(&data->SetupEvent),
                              waiterForEvent(&notify->CompletionEvent),
                              waiterForEvent(&out->CompletionEvent));
        if (R_VALUE(rc) == KERNELRESULT(TimedOut))
            continue;
        TRY(rc);
        if (!which)
            return 0;
        if (which == 1)
            eventClear(changed);
        else if (which <= 3)
            TRY(control(which == 2 ? comm : data));
        else if (which == 4) {
            u32 actual;
            TRY(complete(notify, note_id, &actual));
            notifying = false;
        } else {
            u32 actual;
            TRY(complete(out, read_id, &actual));
            reading = false;
            atomic_fetch_add(&received, 1);
            if (!read_ntb(rx, actual, frame)) {
                TRY(tx_error);
                atomic_fetch_add(&bad, 1);
            }
        }
    }
}

static void worker(void *unused) {
    (void)unused;
    // One registration per explicit test. Leave the last request visible
    // on detach or failure instead of triggering another Windows attach.
    link_state = (Link){0};
    tx_error = 0;
    sequence = alt = 0;
    announce = false;
    Result rc = usbDsInitialize();
    if (R_SUCCEEDED(rc)) {
        rc = configure();
        if (R_SUCCEEDED(rc)) {
            rc = serve();
            atomic_store(&error, rc);
            atomic_store(&stopped, 1);
            usbDsEndpoint_Cancel(out);
            usbDsEndpoint_Cancel(in);
            usbDsEndpoint_Cancel(notify);
            usbDsDisable();
        }
        usbDsExit();
    }
    atomic_store(&port, 0);
    atomic_store(&leased, 0);
    atomic_store(&error, rc);
    atomic_store(&stopped, 1);
}

// Only the settings page (or standalone main) owns the worker.
#include "worker.inc"
static bool draining;

void artemis_usb_start(void) {
    draining = !reap_usb_worker(0);
    if (draining) return;
    state = setup = received = sent = bad = port = error = failed_line = leased = negotiated = 0;
    resets = stopped = setup_index = setup_value = status_failures = 0;
    ueventCreate(&stop, false);
    Result rc = threadCreate(&thread, worker, NULL, NULL, 0x8000, 0x2c, -2);
    if (R_SUCCEEDED(rc)) {
        rc = threadStart(&thread);
        if (R_FAILED(rc))
            threadClose(&thread);
    }
    if (R_FAILED(rc))
        atomic_store(&error, rc);
    else
        running = true;
}

void artemis_usb_status(u32 values[16]) {
    if (draining) {
        memset(values, 0, 16 * sizeof(*values));
        values[14] = reap_usb_worker(0) ? 1 : 2;
        values[15] = 0;
        return;
    }
    const u32 snapshot[] = {state, setup, received, sent, bad, port, error, failed_line, leased,
                            negotiated, setup_index, setup_value, status_failures, resets, stopped, 0};
    memcpy(values, snapshot, sizeof snapshot);
}

#ifndef ARTEMIS_CLIENT
int main(void) {
    consoleInit(NULL);
    padConfigureInput(1, HidNpadStyleSet_NpadStandard);
    PadState pad;
    padInitializeDefault(&pad);
    artemis_usb_start();
    printf("AriaNX USB display probe  |  B or + to exit\n");
    while (appletMainLoop()) {
        padUpdate(&pad);
        if (padGetButtonsDown(&pad) & (HidNpadButton_B | HidNpadButton_Plus))
            break;
        printf("\x1b[2;1HUSB state %u  Last setup %04x  Error %08x at line %u\n"
               "RX %u  TX %u  Invalid %u\n",
               atomic_load(&state), atomic_load(&setup), atomic_load(&error),
               atomic_load(&failed_line), atomic_load(&received), atomic_load(&sent),
               atomic_load(&bad));
        printf("NCM request stage %u  DHCP lease %s   \n", atomic_load(&negotiated),
               atomic_load(&leased) ? "192.168.247.2" : "none         ");
        unsigned candidate = atomic_load(&port);
        if (candidate)
            printf("Unpaired candidate 192.168.247.2:%u       \n", candidate);
        else
            printf("%s  Resets %u       \n", atomic_load(&stopped) ? "Stopped. Restart probe." :
                   "Waiting for USB host offer...", atomic_load(&resets));
        consoleUpdate(NULL);
    }
    if (!artemis_usb_finish()) svcExitProcess();
    consoleExit(NULL);
    return 0;
}
#endif
