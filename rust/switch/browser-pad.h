// Included after switch.h. All reads and applet transitions run on the main thread.
#pragma once

typedef struct {
    PadState pad;
    u64 suppressed;
#ifdef ARTEMIS_CLIENT
    u32 style;
    u64 held;
#endif
} BrowserSource;

typedef struct {
    BrowserSource player;
#ifdef ARTEMIS_CLIENT
    BrowserSource handheld;
    HidNpadJoyHoldType hold;
    HidNpadHandheldActivationMode activation;
    bool restore_hold, restore_activation;
#endif
    bool cancel_touch;
} BrowserPad;

// libnx hidInitializeNpad aborts on failure. Mirror its _hidActivateNpad
// requests so startup can report a service error and return to hbmenu.
static Result browser_activate_npad(void) {
    const u64 aruid = appletGetAppletResourceUserId();
    if (hosversionBefore(5, 0, 0))
        return serviceDispatchIn(hidGetServiceSession(), 103, aruid, .in_send_pid = true);

    const struct {
        u32 revision, padding;
        u64 aruid;
    } request = {
        hosversionAtLeast(18, 0, 0) ? 5u :
        hosversionAtLeast(8, 0, 0) ? 3u :
        hosversionAtLeast(6, 0, 0) ? 2u : 1u,
        0, aruid
    };
    return serviceDispatchIn(hidGetServiceSession(), 109, request, .in_send_pid = true);
}

static void browser_pad_interrupt(BrowserPad *input) {
    input->player.suppressed = UINT64_MAX;
#ifdef ARTEMIS_CLIENT
    input->handheld.suppressed = UINT64_MAX;
#endif
    input->cancel_touch = true;
}

static Result browser_pad_open(BrowserPad *input) {
    // Same order as padConfigureInput. Playback expands the supported IDs.
    const HidNpadIdType ids[] = {HidNpadIdType_No1, HidNpadIdType_Handheld};
    Result rc = browser_activate_npad();
    if (R_FAILED(rc)) return rc;
    rc = hidSetSupportedNpadIdType(ids, 2);
    if (R_FAILED(rc)) return rc;
    rc = hidSetSupportedNpadStyleSet(HidNpadStyleSet_NpadStandard);
    if (R_FAILED(rc)) return rc;
#ifdef ARTEMIS_CLIENT
    // Borealis requests sideways Joy-Cons and permits one attached half.
    // Keep these modes throughout gameplay. Never change an unread setting.
    input->restore_hold = R_SUCCEEDED(hidGetNpadJoyHoldType(&input->hold)) &&
        input->hold != HidNpadJoyHoldType_Horizontal &&
        R_SUCCEEDED(hidSetNpadJoyHoldType(HidNpadJoyHoldType_Horizontal));
    input->restore_activation = R_SUCCEEDED(hidGetNpadHandheldActivationMode(&input->activation)) &&
        input->activation != HidNpadHandheldActivationMode_Single &&
        R_SUCCEEDED(hidSetNpadHandheldActivationMode(HidNpadHandheldActivationMode_Single));
    // A unified PadState would mix a real handheld D-pad with JoyLeft faces.
    padInitialize(&input->player.pad, HidNpadIdType_No1);
    padInitialize(&input->handheld.pad, HidNpadIdType_Handheld);
#else
    padInitializeDefault(&input->player.pad);
#endif
    browser_pad_interrupt(input);
    return 0;
}

static void browser_pad_close(BrowserPad *input) {
#ifdef ARTEMIS_CLIENT
    if (input->restore_activation && R_SUCCEEDED(hidSetNpadHandheldActivationMode(input->activation)))
        input->restore_activation = false;
    if (input->restore_hold && R_SUCCEEDED(hidSetNpadJoyHoldType(input->hold)))
        input->restore_hold = false;
#else
    (void)input;
#endif
}

#ifdef ARTEMIS_CLIENT
// Same logical buttons as artemis-pad's sideways layout. Keep stick motion
// in the navigation bits so moving the stick never records a button binding.
static u64 browser_half_buttons(u64 down) {
    static const struct { u64 physical, logical; } map[] = {
        {HidNpadButton_Down | HidNpadButton_X, HidNpadButton_A},
        {HidNpadButton_Left | HidNpadButton_A, HidNpadButton_B},
        {HidNpadButton_Right | HidNpadButton_Y, HidNpadButton_X},
        {HidNpadButton_Up | HidNpadButton_B, HidNpadButton_Y},
        {HidNpadButton_StickL | HidNpadButton_StickR, HidNpadButton_StickL},
        {HidNpadButton_Minus | HidNpadButton_Plus, HidNpadButton_Plus},
        {HidNpadButton_AnySL, HidNpadButton_L},
        {HidNpadButton_AnySR, HidNpadButton_R},
        {HidNpadButton_StickLRight | HidNpadButton_StickRLeft, HidNpadButton_StickLUp},
        {HidNpadButton_StickLDown | HidNpadButton_StickRUp, HidNpadButton_StickLRight},
        {HidNpadButton_StickLLeft | HidNpadButton_StickRRight, HidNpadButton_StickLDown},
        {HidNpadButton_StickLUp | HidNpadButton_StickRDown, HidNpadButton_StickLLeft},
    };
    u64 logical = 0;
    for (size_t i = 0; i < sizeof(map) / sizeof(*map); ++i)
        if (down & map[i].physical) logical |= map[i].logical;
    return logical;
}
#endif

static u64 browser_source_poll(BrowserSource *input) {
    padUpdate(&input->pad);
#ifdef ARTEMIS_CLIENT
    input->held = 0;
#endif
    if (!padIsConnected(&input->pad)) {
        input->suppressed = UINT64_MAX;
        return 0;
    }
#ifdef ARTEMIS_CLIENT
    const u32 current_style = padGetStyleSet(&input->pad);
    if (current_style != input->style) {
        input->suppressed = UINT64_MAX;
        input->style = current_style;
    }
#endif
    // Ignore buttons carried over from hbmenu, an applet, or a disconnect
    // until each is released. Other buttons remain available immediately.
    input->suppressed &= padGetButtons(&input->pad);
    u64 down = padGetButtonsDown(&input->pad) & ~input->suppressed;
#ifdef ARTEMIS_CLIENT
    input->held = padGetButtons(&input->pad) & ~input->suppressed;
    if (current_style == HidNpadStyleTag_NpadJoyLeft || current_style == HidNpadStyleTag_NpadJoyRight) {
        input->held = browser_half_buttons(input->held);
        return browser_half_buttons(down);
    }
#endif
    return down;
}

static u64 browser_pad_poll(BrowserPad *input, bool *cancel_touch) {
    // A nested keyboard poll must not consume a pending touch cancellation.
    if (cancel_touch) {
        *cancel_touch = input->cancel_touch;
        input->cancel_touch = false;
    }
    u64 down = browser_source_poll(&input->player);
#ifdef ARTEMIS_CLIENT
    down |= browser_source_poll(&input->handheld);
#endif
    return down;
}
