// Claim a USB mouse from the system and queue every report it sends. A mouse
// the system already holds is claimed when it is plugged in again.
#include <string.h>
#include <switch.h>

#define REPORT_SIZE 64
#define RING 1024

typedef struct { u8 length, data[REPORT_SIZE - 1]; } Report;

// Mirrors Status in raw_mouse.rs.
typedef struct {
    u32 claimed, generation, reports, dropped, result, descriptor_length;
} Status;

static Report ring[RING];
static u32 head, tail, stopping;
static Status status;
static u8 descriptor[0x1000] __attribute__((aligned(0x1000)));
// The system keeps this mapped while a transfer is pending.
static u8 buffer[0x1000] __attribute__((aligned(0x1000)));
static Thread worker;
static bool running;

#define LOAD(x) __atomic_load_n(&(x), __ATOMIC_ACQUIRE)
#define STORE(x, v) __atomic_store_n(&(x), (v), __ATOMIC_RELEASE)

static void push(u32 length) {
    u32 at = head;
    if (at - LOAD(tail) == RING) {
        ++status.dropped;
        return;
    }
    Report *report = &ring[at % RING];
    report->length = length < sizeof(report->data) ? length : sizeof(report->data);
    memcpy(report->data, buffer, report->length);
    STORE(head, at + 1);
    ++status.reports;
}

static bool still_held(s32 id) {
    UsbHsInterface held[4];
    s32 count = 0;
    if (R_FAILED(usbHsQueryAcquiredInterfaces(held, sizeof(held), &count))) return true;
    for (s32 i = 0; i < count && i < 4; ++i)
        if (held[i].inf.ID == id) return true;
    return false;
}

static void read_reports(UsbHsClientIfSession *session, UsbHsClientEpSession *ep, u32 size) {
    Event *done = usbHsEpGetXferEvent(ep);
    u64 second = armNsToTicks(1000000000ULL), check = armGetSystemTick() + second;
    bool pending = false;
    u32 failures = 0;
    while (!LOAD(stopping) && failures < 8) {
        if (armGetSystemTick() >= check) {
            if (!still_held(usbHsIfGetID(session))) return;
            check += second;
        }
        if (!pending) {
            u32 id;
            status.result = usbHsEpPostBufferAsync(ep, buffer, size, 0, &id);
            if (R_FAILED(status.result)) return;
            pending = true;
        }
        if (R_FAILED(eventWait(done, 20000000ULL))) continue;
        eventClear(done);
        UsbHsXferReport report;
        u32 count = 0;
        status.result = usbHsEpGetXferReport(ep, &report, 1, &count);
        if (R_FAILED(status.result)) return;
        if (!count) continue;
        pending = false;
        if (R_FAILED(report.res)) {
            status.result = report.res;
            ++failures;
            continue;
        }
        failures = 0;
        if (report.transferredSize && report.transferredSize <= size) push(report.transferredSize);
    }
}

// Returns false if the mouse could not be used.
static bool serve(UsbHsInterface *entry) {
    struct usb_endpoint_descriptor *desc = NULL;
    for (int i = 0; i < 15 && !desc; ++i) {
        struct usb_endpoint_descriptor *e = &entry->inf.input_endpoint_descs[i];
        if (e->bLength && (e->bEndpointAddress & USB_ENDPOINT_IN) &&
            (e->bmAttributes & 3) == USB_TRANSFER_TYPE_INTERRUPT)
            desc = e;
    }
    if (!desc) return false;
    UsbHsClientIfSession session = {0};
    status.result = usbHsAcquireUsbIf(&session, entry);
    if (R_FAILED(status.result)) return false;
    u16 number = entry->inf.interface_desc.bInterfaceNumber;
    u32 length = 0;
    // GET_DESCRIPTOR for the report descriptor, then SET_PROTOCOL (report), in
    // case the system left the mouse in the narrower boot protocol.
    status.result = usbHsIfCtrlXfer(&session, 0x81, 0x06, 0x2200, number, sizeof(descriptor),
                                    descriptor, &length);
    bool used = false;
    if (R_SUCCEEDED(status.result) && length && length <= sizeof(descriptor)) {
        u32 ignored = 0;
        usbHsIfCtrlXfer(&session, 0x21, 0x0b, 1, number, 0, buffer, &ignored);
        UsbHsClientEpSession ep = {0};
        u32 size = desc->wMaxPacketSize & 0x7ff;
        if (!size || size > REPORT_SIZE - 1) size = REPORT_SIZE - 1;
        status.result = usbHsIfOpenUsbEp(&session, &ep, 1, size, desc);
        if (R_SUCCEEDED(status.result)) {
            status.descriptor_length = length;
            ++status.generation;
            STORE(status.claimed, 1);
            read_reports(&session, &ep, size);
            STORE(status.claimed, 0);
            usbHsEpClose(&ep);
            used = true;
        }
    }
    usbHsIfClose(&session);
    return used;
}

static void run(void *unused) {
    (void)unused;
    // The system requires a filter that no other process is using.
    UsbHsInterfaceFilter mice = {
        .Flags = UsbHsInterfaceFilterFlags_bInterfaceClass |
                 UsbHsInterfaceFilterFlags_bInterfaceProtocol,
        .bInterfaceClass = USB_CLASS_HID,
        .bInterfaceProtocol = 2,
    };
    status.result = usbHsInitialize();
    if (R_FAILED(status.result)) return;
    Event arrived;
    u8 index = 0;
    for (; index < 3; ++index) {
        status.result = usbHsCreateInterfaceAvailableEvent(&arrived, false, index, &mice);
        if (R_SUCCEEDED(status.result)) break;
    }
    if (index < 3) {
        while (!LOAD(stopping)) {
            // The event wakes at once for a replug. The timeout is a fallback.
            if (R_SUCCEEDED(eventWait(&arrived, 4000000ULL))) eventClear(&arrived);
            UsbHsInterface found[4];
            s32 count = 0;
            if (R_SUCCEEDED(usbHsQueryAvailableInterfaces(&mice, found, sizeof(found), &count)) &&
                count > 0 && !serve(&found[0]))
                svcSleepThread(500000000LL);
        }
        usbHsDestroyInterfaceAvailableEvent(&arrived, index);
    }
    usbHsExit();
}

bool artemis_raw_mouse_start(void) {
    if (running) return false;
    head = tail = stopping = 0;
    memset(&status, 0, sizeof(status));
    // Just ahead of the video decoder. The thread sleeps between reports.
    if (R_FAILED(threadCreate(&worker, run, NULL, NULL, 0x4000, 0x2b, -2))) return false;
    if (R_FAILED(threadStart(&worker))) {
        threadClose(&worker);
        return false;
    }
    return running = true;
}

void artemis_raw_mouse_stop(void) {
    if (!running) return;
    STORE(stopping, 1);
    threadWaitForExit(&worker);
    threadClose(&worker);
    running = false;
}

void artemis_raw_mouse_status(Status *out) {
    *out = status;
    out->claimed = LOAD(status.claimed);
}

// Valid while claimed. The descriptor changes only between claims.
u32 artemis_raw_mouse_descriptor(u8 *out, u32 capacity) {
    u32 length = status.descriptor_length < capacity ? status.descriptor_length : capacity;
    memcpy(out, descriptor, length);
    return length;
}

u32 artemis_raw_mouse_read(Report *out, u32 capacity) {
    u32 at = tail, end = LOAD(head), count = 0;
    while (at != end && count < capacity) out[count++] = ring[at++ % RING];
    STORE(tail, at);
    return count;
}
