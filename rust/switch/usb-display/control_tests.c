// Replay Windows EP0 requests against the same handler as the Switch.
// Substitute only the service calls, events and single-threaded counters.
#include "ncm.h"
#include "bulk.h"
#include <assert.h>
#include <stdio.h>

typedef uint8_t u8;
typedef uint32_t Result, u32;
typedef uint64_t u64;
typedef unsigned Event, UsbDsReportData;
typedef struct {
    unsigned interface_index;
    bool initialized;
    Event SetupEvent, CtrlInCompletionEvent, CtrlOutCompletionEvent;
} UsbDsInterface;
static struct usb_control_setup {
    u8 bmRequestType, bRequest;
    uint16_t wValue, wIndex, wLength;
} packet;
static UsbDsInterface interfaces[2] = {{0, true, 0, 1, 2}, {1, true, 0, 1, 2}};
static UsbDsInterface *comm = interfaces, *data = interfaces + 1;
static u32 setup, setup_index, setup_value, status_failures, input_size, negotiated;
static u8 ctrl[4096], alt;
static bool announce, modern = true;
static unsigned fail, posts, command_seen, bytes;
static bool inbound;

#define TRY(call) do { Result rc_ = (call); if (rc_) return rc_; } while (0)
#define R_FAILED(rc) ((rc) != 0)
#define BAD_TRANSFER 9u
#define MAKERESULT(module, code) 10u
#define atomic_store(p, v) (*(p) = (v))
#define atomic_fetch_add(p, v) (*(p) += (v))
#define eventClear(e) ((void)(e))
#define eventWait(e, timeout) (*(e) == (inbound ? 1u : 2u) ? 0u : 11u)
#define hosversionAtLeast(a,b,c) modern
#define serviceAssumeDomain(s) ((void)0)
#define usbDsInterface_GetSetupPacket(i,p,n) (memcpy(p, &packet, n), 0u)
#define usbDsInterface_StallCtrl(i) 12u
#define usbDsInterface_GetCtrlInReportData(i,p) (*(p) = posts, 0u)
#define usbDsInterface_GetCtrlOutReportData(i,p) (*(p) = posts, 0u)
#define usbDsParseReportData(p,id,unused,actual) (*(actual) = bytes, *(p) != (id) ? 13u : fail)
#define usbDsInterface_CtrlInPostBufferAsync(i,b,n,id) post(true,b,n,id)
#define usbDsInterface_CtrlOutPostBufferAsync(i,b,n,id) post(false,b,n,id)
#define serviceDispatchInOut(s,cmd,arg,id) dispatch(cmd, arg.size, arg.padding, arg.address, &(id))

static Result post(bool send, void *buf, size_t size, u32 *id) {
    assert(buf == ctrl && size > 0);
    inbound = send;
    bytes = (unsigned)size;
    *id = ++posts;
    if (!send) {
        const u32 ntb = 8192;
        assert(size == sizeof ntb);
        memcpy(buf, &ntb, size);
    }
    return 0;
}

static Result dispatch(unsigned cmd, u32 size, u32 padding, u64 address, u32 *id) {
    assert(!size && !padding && !address);
    command_seen = cmd;
    inbound = cmd == 3 || cmd == 5;
    bytes = 0;
    *id = ++posts;
    return 0;
}

#include "control.inc"
static u32 setups, winusb_sent;
#include "winusb.inc"

static void test_winusb(void) {
    modern = true;
    // Windows reads the whole set at once, or a shorter prefix.
    const uint16_t lengths[] = {WINUSB_SIZE, 10, 4096};
    for (unsigned i = 0; i < 3; ++i) {
        unsigned before = posts;
        packet = (struct usb_control_setup){0xc0, WINUSB_REQUEST, 0, WINUSB_INDEX, lengths[i]};
        assert(!winusb_control(comm) && posts == before + 2 && command_seen == 4);
        assert(winusb_sent == i + 1 && setups == i + 1 && ctrl[8] == WINUSB_SIZE);
    }
    packet = (struct usb_control_setup){1, 11, 0, 0, 0};
    assert(!winusb_control(comm) && command_seen == 3);
    packet = (struct usb_control_setup){0xc0, WINUSB_REQUEST, 0, 8, WINUSB_SIZE};
    assert(winusb_control(comm) == 12 && winusb_sent == 3 && setup_index == 8);
    packet = (struct usb_control_setup){1, 11, 1, 0, 0};
    assert(winusb_control(comm) == 12);
    puts("WinUSB descriptor request, short read and stall passed");
}

void test_control(void) {
    input_size = NTB_SIZE;
    packet = (struct usb_control_setup){1, 11, 0, 1, 0};
    fail = 0x828c;
    assert(control(data) == fail && posts == 1 && command_seen == 3);
    assert(status_failures == 1 && !alt && !announce && !negotiated);
    assert(setup == 0x010b && setup_index == 1 && setup_value == 0);
    fail = 0;
    assert(control(data) == 0 && !alt && !announce);
    packet = (struct usb_control_setup){0xa1, 0x80, 0, 0, 28};
    assert(control(comm) == 0 && posts == 4 && command_seen == 4);
    assert(!memcmp(ctrl, parameters, 28) && negotiated == 1);
    packet = (struct usb_control_setup){0x21, 0x86, 0, 0, 4};
    assert(control(comm) == 0 && posts == 6 && command_seen == 3);
    assert(input_size == 8192 && negotiated == 2 && !announce);
    packet = (struct usb_control_setup){1, 11, 1, 1, 0};
    fail = 0x828c;
    assert(control(data) == fail && !alt && !announce);
    fail = 0;
    assert(control(data) == 0 && alt == 1 && announce);
    packet.wValue = 2;
    assert(control(data) == 12 && posts == 8);
    modern = false;
    packet.wValue = 0;
    assert(control(data) == 0 && command_seen == 5 && !alt);
    packet = (struct usb_control_setup){0x81, 10, 0, 1, 1};
    assert(control(data) == 0 && command_seen == 6 && !ctrl[0]);
    test_winusb();
    puts("USB control replay passed: SET_INTERFACE, failure, NTB setup and activation");
}
