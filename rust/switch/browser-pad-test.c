// Test the actual startup and input adapter against a recording libnx shim.
#include <assert.h>
#include <stdbool.h>
#include <stdint.h>
#include <string.h>
#include "forwarder-exit.h"

typedef uint64_t u64;
typedef uint32_t u32, Result, HidNpadIdType;
typedef struct { u64 current, previous; HidNpadIdType id; } PadState;
#ifndef ARTEMIS_BROWSER_TEST_PROBE
#define ARTEMIS_CLIENT 1
#endif
#ifdef ARTEMIS_CLIENT
typedef enum { HidNpadJoyHoldType_Vertical, HidNpadJoyHoldType_Horizontal } HidNpadJoyHoldType;
typedef enum {
    HidNpadHandheldActivationMode_Dual, HidNpadHandheldActivationMode_Single,
    HidNpadHandheldActivationMode_None
} HidNpadHandheldActivationMode;
static HidNpadJoyHoldType hold;
static HidNpadHandheldActivationMode activation;
static bool fail_hold_read, fail_activation_write;
static u32 hold_writes, activation_writes;
static Result hidGetNpadJoyHoldType(HidNpadJoyHoldType *out) {
    if (fail_hold_read) return 1;
    *out = hold;
    return 0;
}
static Result hidSetNpadJoyHoldType(HidNpadJoyHoldType value) {
    ++hold_writes;
    hold = value;
    return 0;
}
static Result hidGetNpadHandheldActivationMode(HidNpadHandheldActivationMode *out) {
    *out = activation;
    return 0;
}
static Result hidSetNpadHandheldActivationMode(HidNpadHandheldActivationMode value) {
    ++activation_writes;
    if (fail_activation_write) return 1;
    activation = value;
    return 0;
}
enum {
    HidNpadStyleTag_NpadFullKey = 1, HidNpadStyleTag_NpadHandheld = 2,
    HidNpadStyleTag_NpadJoyDual = 4, HidNpadStyleTag_NpadJoyLeft = 8, HidNpadStyleTag_NpadJoyRight = 16,
    HidNpadButton_A = 1, HidNpadButton_B = 2, HidNpadButton_X = 4, HidNpadButton_Y = 8,
    HidNpadButton_StickL = 16, HidNpadButton_StickR = 32, HidNpadButton_L = 64, HidNpadButton_R = 128,
    HidNpadButton_Plus = 1024, HidNpadButton_Minus = 2048,
    HidNpadButton_Left = 1 << 12, HidNpadButton_Up = 1 << 13, HidNpadButton_Right = 1 << 14,
    HidNpadButton_Down = 1 << 15, HidNpadButton_StickLLeft = 1 << 16, HidNpadButton_StickLUp = 1 << 17,
    HidNpadButton_StickLRight = 1 << 18, HidNpadButton_StickLDown = 1 << 19,
    HidNpadButton_StickRLeft = 1 << 20, HidNpadButton_StickRUp = 1 << 21,
    HidNpadButton_StickRRight = 1 << 22, HidNpadButton_StickRDown = 1 << 23,
    HidNpadButton_AnySL = (1 << 24) | (1 << 26), HidNpadButton_AnySR = (1 << 25) | (1 << 27)
};
#endif
enum { HidNpadIdType_No1 = 0, HidNpadIdType_Handheld = 32, HidNpadStyleSet_NpadStandard = 31 };
static u32 version, step, fail_at, revision;
static u64 buttons;
static bool connected;
#define R_FAILED(rc) ((rc) != 0)
#define R_SUCCEEDED(rc) ((rc) == 0)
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
#ifdef ARTEMIS_CLIENT
static u32 style = HidNpadStyleTag_NpadFullKey;
static u64 handheld_buttons;
static bool handheld_connected;
static void padInitialize(PadState *pad, HidNpadIdType id) {
    assert(next(id == HidNpadIdType_No1 ? 4u : 5u) == 0);
    *pad = (PadState){.id = id};
}
#define padIsConnected(p) ((p)->id == HidNpadIdType_Handheld ? handheld_connected : connected)
#define padGetStyleSet(p) ((p)->id == HidNpadIdType_Handheld ? HidNpadStyleTag_NpadHandheld : style)
#else
static void padInitializeDefault(PadState *pad) {
    assert(next(4) == 0);
    memset(pad, 0, sizeof(*pad));
}
#define padIsConnected(p) connected
#endif
static void padUpdate(PadState *pad) {
    pad->previous = pad->current;
#ifdef ARTEMIS_CLIENT
    if (pad->id == HidNpadIdType_Handheld) {
        pad->current = handheld_connected ? handheld_buttons : 0;
        return;
    }
#endif
    pad->current = connected ? buttons : 0;
}
#define padGetButtons(p) ((p)->current)
#define padGetButtonsDown(p) ((p)->current & ~(p)->previous)

#include "browser-pad.h"

#ifdef ARTEMIS_CLIENT
// Add host opens a keyboard applet. A held Add or keyboard confirm
// must not be regenerated as a new edge when the pairing dialog closes.
static void pairing_buttons(BrowserPad *input) {
    buttons = 0;
    assert(browser_pad_poll(input, NULL) == 0);
    buttons = HidNpadButton_X;
    assert(browser_pad_poll(input, NULL) == HidNpadButton_X);
    browser_pad_interrupt(input);
    buttons |= HidNpadButton_A;
    bool cancel = false;
    assert(browser_pad_poll(input, &cancel) == 0 && cancel);
    for (unsigned frame = 0; frame < 600; ++frame)
        assert(browser_pad_poll(input, &cancel) == 0 && !cancel);

    // Back can still cancel immediately, but holding it cannot exit too.
    buttons |= HidNpadButton_B;
    assert(browser_pad_poll(input, NULL) == HidNpadButton_B);
    assert(browser_pad_poll(input, NULL) == 0);
    buttons = 0;
    assert(browser_pad_poll(input, NULL) == 0);
    buttons = HidNpadButton_A;
    assert(browser_pad_poll(input, NULL) == HidNpadButton_A);
    for (unsigned frame = 0; frame < 600; ++frame)
        assert(browser_pad_poll(input, NULL) == 0);
}

static void joycon_navigation(BrowserPad *input) {
    // Same logical layout as Sample::from on either sideways half.
    const u64 mappings[][3] = {
        {HidNpadButton_Down, HidNpadButton_X, HidNpadButton_A},
        {HidNpadButton_Left, HidNpadButton_A, HidNpadButton_B},
        {HidNpadButton_Right, HidNpadButton_Y, HidNpadButton_X},
        {HidNpadButton_Up, HidNpadButton_B, HidNpadButton_Y},
        {HidNpadButton_StickL, HidNpadButton_StickR, HidNpadButton_StickL},
        {HidNpadButton_Minus, HidNpadButton_Plus, HidNpadButton_Plus},
        {1 << 24, 1 << 26, HidNpadButton_L},
        {1 << 25, 1 << 27, HidNpadButton_R},
        {HidNpadButton_StickLRight, HidNpadButton_StickRLeft, HidNpadButton_StickLUp},
        {HidNpadButton_StickLDown, HidNpadButton_StickRUp, HidNpadButton_StickLRight},
        {HidNpadButton_StickLLeft, HidNpadButton_StickRRight, HidNpadButton_StickLDown},
        {HidNpadButton_StickLUp, HidNpadButton_StickRDown, HidNpadButton_StickLLeft}
    };
    connected = true;
    for (size_t side = 0; side < 2; ++side) {
        style = side ? HidNpadStyleTag_NpadJoyRight : HidNpadStyleTag_NpadJoyLeft;
        buttons = mappings[0][side];
        // Do not activate anything when the controller style changes.
        assert(browser_pad_poll(input, NULL) == 0);
        for (size_t i = 0; i < sizeof(mappings) / sizeof(*mappings); ++i) {
            buttons = 0;
            assert(browser_pad_poll(input, NULL) == 0);
            buttons = mappings[i][side];
            assert(browser_pad_poll(input, NULL) == mappings[i][2]);
            assert(input->player.held == mappings[i][2]);
            assert(browser_pad_poll(input, NULL) == 0);
        }
    }
    // A handheld D-pad and a rotated Joy-Con face can coexist.
    handheld_connected = true;
    buttons = 0;
    assert(browser_pad_poll(input, NULL) == 0);
    buttons = HidNpadButton_X;
    handheld_buttons = HidNpadButton_Down;
    assert(browser_pad_poll(input, NULL) == (HidNpadButton_A | HidNpadButton_Down));
    browser_pad_interrupt(input);
    buttons = HidNpadButton_A;
    handheld_buttons = HidNpadButton_Plus;
    assert(browser_pad_poll(input, NULL) == 0);
    buttons |= HidNpadButton_B;
    assert(browser_pad_poll(input, NULL) == HidNpadButton_Y);
}
#endif

int main(void) {
    const char loader[] = "sphaira 1.0";
    const u64 forwarder = UINT64_C(0x05446530aca7e000);
    assert(sphaira_home_forwarder(forwarder, loader, sizeof(loader)));
    assert(!sphaira_home_forwarder(UINT64_C(0x01006f8002326000), loader, sizeof(loader)));
    assert(!sphaira_home_forwarder(forwarder, "nx-hbloader", 11));
    assert(!sphaira_home_forwarder(forwarder, loader, 4));
    assert(!sphaira_home_forwarder(forwarder, NULL, 0));
    BrowserPad input = {0};
    const u32 cases[][2] = {{0,0}, {4,0}, {5,1}, {6,2}, {7,2}, {8,3}, {17,3}, {18,5}, {22,5}};
    for (size_t i = 0; i < sizeof(cases) / sizeof(*cases); ++i) {
        version = cases[i][0];
        revision = cases[i][1];
        for (fail_at = 3; fail_at > 0; --fail_at) {
            step = 0;
            assert(browser_pad_open(&input) == 0x100u + fail_at);
            assert(step == fail_at);
            browser_pad_close(&input);
        }
        step = 0;
        assert(browser_pad_open(&input) == 0);
#ifdef ARTEMIS_CLIENT
        assert(step == 5);
        assert(hold == HidNpadJoyHoldType_Horizontal);
        assert(activation == HidNpadHandheldActivationMode_Single);
#else
        assert(step == 4);
#endif
        browser_pad_close(&input);
#ifdef ARTEMIS_CLIENT
        assert(hold == HidNpadJoyHoldType_Vertical);
        assert(activation == HidNpadHandheldActivationMode_Dual);
#endif
    }
    step = 0;
    assert(!browser_pad_open(&input));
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
#ifdef ARTEMIS_CLIENT
    pairing_buttons(&input);
    joycon_navigation(&input);
#endif
    browser_pad_close(&input);
#ifdef ARTEMIS_CLIENT
    // Optional capabilities must fail independently without changing unread state.
    hold_writes = activation_writes = step = 0;
    fail_hold_read = fail_activation_write = true;
    activation = HidNpadHandheldActivationMode_None;
    assert(!browser_pad_open(&input));
    browser_pad_close(&input);
    assert(!hold_writes && activation_writes == 1);
    assert(hold == HidNpadJoyHoldType_Vertical && activation == HidNpadHandheldActivationMode_None);

    // Respect a mode inherited from the caller and restore the non-default prior value.
    hold = HidNpadJoyHoldType_Horizontal;
    fail_hold_read = fail_activation_write = false;
    step = 0;
    assert(!browser_pad_open(&input));
    assert(activation == HidNpadHandheldActivationMode_Single);
    browser_pad_close(&input);
    browser_pad_close(&input);
    assert(!hold_writes && activation_writes == 3);
    assert(hold == HidNpadJoyHoldType_Horizontal && activation == HidNpadHandheldActivationMode_None);
#endif
    return 0;
}
