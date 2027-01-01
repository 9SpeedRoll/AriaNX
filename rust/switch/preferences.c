// Switch-only preferences bridge. The application's single pad and console
// remain owned by main.c. Run on the applet thread only.
#include <switch.h>
#include <string.h>

extern uint64_t artemis_poll_input(void);
extern int artemis_keyboard_status(void);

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
    int status = artemis_keyboard_status();
    if (status != 1)
        return status;
    SwkbdConfig keyboard;
    if (R_FAILED(swkbdCreate(&keyboard, 0)))
        return -1;
    if (flags & 2) {
        swkbdConfigMakePresetPassword(&keyboard);
    } else {
        swkbdConfigMakePresetDefault(&keyboard);
        swkbdConfigSetType(&keyboard, flags & 1 ? SwkbdType_NumPad : SwkbdType_Normal);
        if (flags & 4) {
            swkbdConfigSetLeftOptionalSymbolKey(&keyboard, "-");
            swkbdConfigSetRightOptionalSymbolKey(&keyboard, ".");
        }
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
    status = artemis_keyboard_status();
    if (status != 1)
        return status;
    if (R_FAILED(rc))
        return rc == MAKERESULT(Module_Libnx, LibnxError_LibAppletBadExit) ? 0 : -1;
    return 1;
}

// Collect physical edges only. Rust owns the countdown and may have
// suspended the console. artemis_poll_input also checks applet exit.
uint64_t artemis_preferences_capture(uint32_t millis) {
    const uint64_t start = armGetSystemTick();
    const uint64_t duration = (millis > 4000 ? 4000 : millis) * 1000000ULL;
    uint64_t mask = 0;
    while (armTicksToNs(armGetSystemTick() - start) < duration) {
        uint64_t keys = artemis_poll_input();
        if (keys == UINT64_MAX)
            return UINT64_MAX;
        mask |= keys & 0xffff;
        svcSleepThread(4000000);
    }
    return mask;
}
