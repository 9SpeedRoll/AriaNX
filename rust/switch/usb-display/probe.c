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
            atomic_store(&failed_line, __LINE__);                                                  \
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

static Result stage(UsbDsInterface *iface, bool send, size_t n) {
    Event *done = send ? &iface->CtrlInCompletionEvent : &iface->CtrlOutCompletionEvent;
    u32 id, actual;
    eventClear(done);
    TRY(send ? usbDsInterface_CtrlInPostBufferAsync(iface, ctrl, n, &id)
             : usbDsInterface_CtrlOutPostBufferAsync(iface, ctrl, n, &id));
    TRY(eventWait(done, 250000000));
    eventClear(done);
    UsbDsReportData reports;
    TRY(send ? usbDsInterface_GetCtrlInReportData(iface, &reports)
             : usbDsInterface_GetCtrlOutReportData(iface, &reports));
    TRY(usbDsParseReportData(&reports, id, NULL, &actual));
    return actual == n ? 0 : BAD_TRANSFER;
}

static Result control(UsbDsInterface *iface) {
    struct usb_control_setup s;
    eventClear(&iface->SetupEvent);
    TRY(usbDsInterface_GetSetupPacket(iface, &s, sizeof s));
    unsigned request = s.bmRequestType * 256u + s.bRequest;
    atomic_store(&setup, request);
    if (s.wIndex != iface->interface_index)
        return usbDsInterface_StallCtrl(iface);
    size_t n = 0;
    memset(ctrl, 0, 32);
    if (request == 0x8100 && s.wLength == 2)
        n = 2;
    else if (request == 0x810a && s.wLength == 1) {
        ctrl[0] = iface == data ? alt : 0;
        n = 1;
    } else if (request == 0x010b && !s.wLength && s.wValue <= (iface == data)) {
        if (iface == data) {
            alt = (u8)s.wValue;
            announce = alt != 0;
        }
        return stage(iface, true, 0);
    } else if (iface == comm) {
        switch (request) {
        case 0xa180: // GET_NTB_PARAMETERS
            memcpy(ctrl, parameters, sizeof parameters);
            n = sizeof parameters;
            atomic_store(&negotiated, 1);
            break;
        case 0xa183:
        case 0xa189:
            n = 2;
            break; // NTB16, no CRC
        case 0xa185:
            memcpy(ctrl, &input_size, 4);
            n = 4;
            break;
        case 0x2186: { // SET_NTB_INPUT_SIZE
            if (s.wLength != 4 || s.wValue)
                break;
            TRY(stage(iface, false, 4));
            u32 requested;
            memcpy(&requested, ctrl, 4);
            if (requested < 2048 || requested > NTB_SIZE)
                break;
            input_size = requested;
            atomic_store(&negotiated, 2);
            announce = true;
            return stage(iface, true, 0);
        }
        case 0x2184:
        case 0x218a:
            if (!s.wValue && !s.wLength)
                return stage(iface, true, 0);
            break;
        case 0x2143: // SET_ETHERNET_PACKET_FILTER
            if (s.wLength)
                break;
            announce = s.wValue != 0;
            atomic_store(&negotiated, 3);
            return stage(iface, true, 0);
        }
    }
    if (!n || !s.wLength)
        return usbDsInterface_StallCtrl(iface);
    TRY(stage(iface, true, n < s.wLength ? n : s.wLength));
    return stage(iface, false, 0);
}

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
            // Some controllers consume SET_INTERFACE internally. Wait for
            // NTB input size or packet filter in that case.
            if (!reading && (alt || atomic_load(&negotiated) >= 2)) {
                TRY(usbDsEndpoint_PostBufferAsync(out, rx, sizeof rx, &read_id));
                reading = true;
            }
            if (!notifying && (announce || connection)) {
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
            return 0; // Reopen only after usbDsExit has released pending DMA.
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
    while (R_FAILED(waitSingle(waiterForUEvent(&stop), 0))) {
        link_state = (Link){0};
        tx_error = 0;
        sequence = alt = 0;
        announce = false;
        Result rc = usbDsInitialize();
        if (R_SUCCEEDED(rc)) {
            rc = configure();
            if (R_SUCCEEDED(rc)) {
                rc = serve();
                // A cable pull can complete a pending URB with an error before
                // its state-change event. Reopen only on confirmed detach.
                UsbState final;
                if (R_FAILED(rc) && R_SUCCEEDED(usbDsGetState(&final)) &&
                    final == UsbState_Detached) {
                    rc = 0;
                    atomic_store(&failed_line, 0);
                }
                usbDsEndpoint_Cancel(out);
                usbDsEndpoint_Cancel(in);
                usbDsEndpoint_Cancel(notify);
                usbDsDisable();
            }
            usbDsExit();
        }
        atomic_store(&port, 0);
        atomic_store(&leased, 0);
        if (R_SUCCEEDED(rc))
            atomic_store(&negotiated, 0);
        atomic_store(&error, rc);
        if (R_FAILED(rc))
            break;
    }
}

// Only the settings page (or standalone main) owns the worker.
static Thread thread;
static bool running;

void artemis_usb_start(void) {
    if (running)
        return;
    state = setup = received = sent = bad = port = error = failed_line = leased = negotiated = 0;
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

void artemis_usb_stop(void) {
    if (!running)
        return;
    ueventSignal(&stop);
    threadWaitForExit(&thread);
    threadClose(&thread);
    running = false;
}

void artemis_usb_status(u32 values[10]) {
    const u32 snapshot[] = {state, setup, received, sent, bad, port, error, failed_line, leased, negotiated};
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
            printf("Waiting for USB host offer...              \n");
        consoleUpdate(NULL);
    }
    artemis_usb_stop();
    consoleExit(NULL);
    return 0;
}
#endif
