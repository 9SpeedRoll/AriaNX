// Test the actual startup and input adapter against a recording libnx shim.
#include <assert.h>
#include <stdbool.h>
#include <stdint.h>
#include <string.h>

typedef uint64_t u64;
typedef uint32_t u32, Result, HidNpadIdType;
typedef struct { u64 current, previous; } PadState;
enum { HidNpadIdType_No1 = 0, HidNpadIdType_Handheld = 32, HidNpadStyleSet_NpadStandard = 31 };
static u32 version, step, fail_at, revision;
static u64 buttons;
static bool connected;
#define R_FAILED(rc) ((rc) != 0)
#define hosversionBefore(major, minor, micro) (version < (major))
#define hosversionAtLeast(major, minor, micro) (version >= (major))
#define appletGetAppletResourceUserId() UINT64_C(0x123400005678abcd)
#define hidGetServiceSession() 99
typedef struct { bool in_send_pid; } Dispatch;
#define serviceDispatchIn(service, id, arg, ...) \
    dispatch(service, id, &(arg), sizeof(arg), (Dispatch){__VA_ARGS__})
static Result next(u32 expected) {
    ++step;
    assert(step == expected);
    return step == fail_at ? 0x100u + step : 0;
}
static Result dispatch(int service, int command, const void *arg, size_t len, Dispatch params) {
    assert(service == 99 && params.in_send_pid);
    assert(command == (revision ? 109 : 103));
    assert(len == (revision ? 16 : 8));
    u64 words[2] = {0};
    memcpy(words, arg, len);
    if (revision) assert(words[0] == revision);
    assert(words[revision != 0] == appletGetAppletResourceUserId());
    return next(1);
}
static Result hidSetSupportedNpadIdType(const HidNpadIdType *ids, size_t count) {
    assert(count == 2 && ids[0] == 0 && ids[1] == 32);
    return next(2);
}
static Result hidSetSupportedNpadStyleSet(u32 styles) {
    assert(styles == HidNpadStyleSet_NpadStandard);
    return next(3);
}
static void padInitializeDefault(PadState *pad) {
    assert(next(4) == 0);
    memset(pad, 0, sizeof(*pad));
}
static void padUpdate(PadState *pad) {
    pad->previous = pad->current;
    pad->current = connected ? buttons : 0;
}
#define padIsConnected(p) connected
#define padGetButtons(p) ((p)->current)
#define padGetButtonsDown(p) ((p)->current & ~(p)->previous)

#include "browser-pad.h"

int main(void) {
    BrowserPad input = {0};
    const u32 cases[][2] = {{0,0}, {4,0}, {5,1}, {6,2}, {7,2}, {8,3}, {17,3}, {18,5}, {22,5}};
    for (size_t i = 0; i < sizeof(cases) / sizeof(*cases); ++i) {
        version = cases[i][0];
        revision = cases[i][1];
        for (fail_at = 3; fail_at > 0; --fail_at) {
            step = 0;
            assert(browser_pad_open(&input) == 0x100u + fail_at);
            assert(step == fail_at);
        }
        step = 0;
        assert(browser_pad_open(&input) == 0 && step == 4);
    }
    bool cancel = false;
    connected = true;
    buttons = 1;
    assert(browser_pad_poll(&input, &cancel) == 0 && cancel);
    buttons = 3;
    assert(browser_pad_poll(&input, &cancel) == 2 && !cancel);
    buttons = 0;
    assert(browser_pad_poll(&input, &cancel) == 0);
    buttons = 1;
    assert(browser_pad_poll(&input, &cancel) == 1);
    browser_pad_interrupt(&input);
    buttons = 2;
    assert(browser_pad_poll(&input, NULL) == 0);
    assert(browser_pad_poll(&input, &cancel) == 0 && cancel);
    connected = false;
    assert(browser_pad_poll(&input, &cancel) == 0 && !cancel);
    connected = true;
    assert(browser_pad_poll(&input, &cancel) == 0);
    buttons = 0;
    assert(browser_pad_poll(&input, &cancel) == 0);
    buttons = 2;
    assert(browser_pad_poll(&input, &cancel) == 2);
    return 0;
}
