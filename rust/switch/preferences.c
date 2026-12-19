// Switch-only preferences bridge. The application's single pad and console
// remain owned by main.c. Run on the applet thread only.
#include <switch.h>
#include <stdio.h>
#include <string.h>

extern uint64_t artemis_poll_input(void);

uint64_t artemis_preferences_language(void) {
    u64 code = 0;
    if (R_SUCCEEDED(setInitialize())) {
        if (R_FAILED(setGetSystemLanguage(&code)))
            code = 0;
        setExit();
    }
    return code;
}

// -2 applet exit, -1 initialization failure, 0 dismissed, 1 submitted.
// Rust bounds the header, guide and initial text by their UTF-16 storage.
int artemis_preferences_keyboard(const char *title, const char *guide,
                                 const char *initial, uint32_t limit, uint32_t flags,
                                 char *out, size_t capacity) {
    if (!title || !guide || !initial || !out || capacity < 4096 || !limit || limit > 120)
        return -1;
    memset(out, 0, capacity);
    if (!appletMainLoop())
        return -2;
    SwkbdConfig keyboard;
    if (R_FAILED(swkbdCreate(&keyboard, 0)))
        return -1;
    if (flags & 2) {
        swkbdConfigMakePresetPassword(&keyboard);
    } else {
        swkbdConfigMakePresetDefault(&keyboard);
        swkbdConfigSetType(&keyboard, flags & 1 ? SwkbdType_NumPad : SwkbdType_Normal);
        swkbdConfigSetInitialText(&keyboard, initial);
    }
    swkbdConfigSetDicFlag(&keyboard, 0);
    swkbdConfigSetReturnButtonFlag(&keyboard, 0);
    swkbdConfigSetStringLenMax(&keyboard, limit);
    swkbdConfigSetHeaderText(&keyboard, title);
    swkbdConfigSetGuideText(&keyboard, guide);
    Result rc = swkbdShow(&keyboard, out, capacity);
    swkbdClose(&keyboard);

    // Drain the submit/cancel edge so it cannot also activate a menu item.
    if (artemis_poll_input() == UINT64_MAX)
        return -2;
    if (R_FAILED(rc))
        return rc == MAKERESULT(Module_Libnx, LibnxError_LibAppletBadExit) ? 0 : -1;
    return 1;
}

// Match ButtonSelectingDialog's four-second window. Even A, B and Plus
// are valid chord members. The Rust caller displays a confirmation after.
uint64_t artemis_preferences_capture(void) {
    const uint64_t start = armGetSystemTick();
    uint64_t mask = 0;
    unsigned previous = 0;
    for (;;) {
        uint64_t elapsed = armTicksToNs(armGetSystemTick() - start);
        if (elapsed >= 4000000000ULL)
            break;
        unsigned left = 4 - (unsigned)(elapsed / 1000000000ULL);
        if (previous != left) {
            printf("\x1b[2J\x1b[HArtemis Switch\n\nPress buttons now   %u s\n", left);
            previous = left;
        }
        uint64_t keys = artemis_poll_input();
        if (keys == UINT64_MAX)
            return UINT64_MAX;
        mask |= keys & 0xffff;
        svcSleepThread(4000000);
    }
    return mask;
}
