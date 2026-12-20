// Included after switch.h. All reads and applet transitions run on the main thread.
#pragma once

typedef struct {
    PadState pad;
    u64 suppressed;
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
    input->suppressed = UINT64_MAX;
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
    padInitializeDefault(&input->pad);
    browser_pad_interrupt(input);
    return 0;
}

static u64 browser_pad_poll(BrowserPad *input, bool *cancel_touch) {
    // A nested keyboard poll must not consume a pending touch cancellation.
    if (cancel_touch) {
        *cancel_touch = input->cancel_touch;
        input->cancel_touch = false;
    }
    padUpdate(&input->pad);
    if (!padIsConnected(&input->pad)) {
        input->suppressed = UINT64_MAX;
        return 0;
    }
    // Ignore buttons carried over from hbmenu, an applet, or a disconnect
    // until each is released. Other buttons remain available immediately.
    input->suppressed &= padGetButtons(&input->pad);
    return padGetButtonsDown(&input->pad) & ~input->suppressed;
}
