// Shared with client/src/lifecycle.rs. libnx dispatches these callbacks while
// pumping applet messages. Never release input, stop a stream or touch the
// default window from inside the callback.
enum {
    EventExit = 1,
    EventBackground = 2,
    EventLibraryApplet = 4,
    EventResume = 8,
    KeepStream = 16
};
static u32 events;
static bool playing, background_pending;
#ifdef ARTEMIS_CLIENT
extern bool artemis_lifecycle_notify(u32 events);
#endif

static bool notify_lifecycle(u32 batch) {
#ifdef ARTEMIS_CLIENT
    if (batch & EventExit) artemis_begin_shutdown();
#if !ARTEMIS_END_STREAM_ON_FOCUS_LOSS
    if (playing) batch |= KeepStream;
#endif
    return artemis_lifecycle_notify(batch);
#else
    return (batch & EventBackground) != 0;
#endif
}

static void on_applet_event(AppletHookType hook, void* unused) {
    (void)unused;
    switch (hook) {
        case AppletHookType_OnExitRequest:
            events |= EventExit;
            break;
        case AppletHookType_OnFocusState:
            switch (appletGetFocusState()) {
                case AppletFocusState_Background: events |= EventBackground; break;
                case AppletFocusState_OutOfFocus: events |= EventLibraryApplet; break;
                default: break;
            }
            break;
        case AppletHookType_OnCaptureButtonShortPressed:
            if (capture_redirected) capture_pressed = true;
            break;
        case AppletHookType_OnResume:
            events |= EventResume;
            break;
        default:
            // appletGetOperationMode() exposes the new display size to Rust.
            break;
    }
}

// The application may be suspended while HOME is up. Wait for the foreground
// before returning to any HID or GPU code. Keep a loss even when the loss and
// return notifications are drained together. An exit request remains sticky.
static u32 pump_events(void) {
    bool notified = false;
    while (!(events & EventExit)) {
        // The pinned libnx appletMainLoop() processes just one notification.
        // Drain a bounded batch so an exit queued behind a dock/focus change
        // normally wins before another frame can be submitted.
        for (unsigned i = 0; i < 32; ++i) {
            u32 message;
            if (R_FAILED(appletGetMessage(&message)))
                break;
            if (!appletProcessMessage(message) || (events & EventExit)) {
                events |= EventExit;
                break;
            }
        }
        if (restore_pending || (events & (EventExit | EventBackground | EventLibraryApplet | EventResume)))
            artemis_release_shortcuts();
        if (events & EventExit)
            break;
        AppletFocusState focus = appletGetFocusState();
        if (focus == AppletFocusState_Background)
            events |= EventBackground;
        else if (focus == AppletFocusState_OutOfFocus)
            events |= EventLibraryApplet;
        else
            break;
        // Signal workers outside libnx callbacks. Do not wait for the
        // foreground to stop processing queued decoder work.
        if (!notified && (events & EventBackground)) {
            notify_lifecycle(events);
            notified = true;
        }
        artemis_release_shortcuts();
        svcSleepThread(16 * 1000 * 1000);
    }
    u32 batch = events;
    events &= EventExit;
    // Only one generation per pump, including a loss followed by resume.
    if (notified && (batch & EventExit))
        notify_lifecycle(EventExit);
    if (!notified && batch && notify_lifecycle(batch))
        batch |= EventBackground;
    if (batch & (EventBackground | EventLibraryApplet | EventResume))
        browser_pad_interrupt(&browser_pad);
    // The software keyboard drains browser input before returning. Preserve
    // a real HOME/sleep event across that nested poll until the stream sees it.
    if (playing && (batch & EventBackground))
        background_pending = true;
    if (!(batch & EventExit))
        update_console();
    return batch;
}

void artemis_lifecycle_begin(void) {
    background_pending = false;
    playing = true;
}

void artemis_lifecycle_end(void) {
    artemis_release_shortcuts();
    playing = false;
    background_pending = false;
    if (events & EventExit)
        return;
    // Playback has its own PadState array. Synchronize the browser pad after
    // playback restores its player-one and handheld IDs, including error paths.
    browser_pad_interrupt(&browser_pad);
    browser_pad_poll(&browser_pad, NULL);
}

uint32_t artemis_lifecycle_poll(void) {
    u32 batch = pump_events();
    if (background_pending) {
        batch |= EventBackground;
        background_pending = false;
    }
#if !ARTEMIS_END_STREAM_ON_FOCUS_LOSS
    batch |= KeepStream;
#endif
    return batch;
}

// Both settings and the in-stream clipboard use the native keyboard.
// Reject the result before it can queue text or a paste on a dead session.
int artemis_keyboard_status(void) {
    u32 batch = pump_events();
    if (batch & EventExit)
        return -2;
    browser_pad_poll(&browser_pad, NULL);
    return (batch & EventBackground) ? 0 : 1;
}

bool artemis_stream_tick(void) {
    return !(pump_events() & EventExit);
}
