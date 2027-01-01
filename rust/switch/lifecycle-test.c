// Exercise the actual applet pump without libnx or a running console.
#include <assert.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#define ARTEMIS_CLIENT 1
#ifndef ARTEMIS_END_STREAM_ON_FOCUS_LOSS
#define ARTEMIS_END_STREAM_ON_FOCUS_LOSS 1
#endif
#define R_FAILED(rc) ((rc) != 0)
typedef uint32_t u32;
typedef enum { AppletFocusState_InFocus, AppletFocusState_Background,
               AppletFocusState_OutOfFocus } AppletFocusState;
typedef enum { AppletHookType_OnExitRequest, AppletHookType_OnFocusState,
               AppletHookType_OnCaptureButtonShortPressed, AppletHookType_OnResume } AppletHookType;
static AppletFocusState fake_focus;
static bool capture_redirected, capture_pressed, restore_pending;
static int browser_pad;
static u32 pending, waits, interruptions, updates, stopped, notifications;
static bool exiting, dispatching;
static void browser_pad_interrupt(int *pad) { assert(pad == &browser_pad); ++interruptions; }
static void browser_pad_poll(int *pad, void *touch) { assert(pad == &browser_pad && !touch); }
static void artemis_release_shortcuts(void) { assert(!dispatching); }
static void update_console(void) { assert(fake_focus == AppletFocusState_InFocus); ++updates; }
static AppletFocusState appletGetFocusState(void) { return fake_focus; }
static int appletGetMessage(u32 *message) {
    if (!pending) return 1;
    *message = pending;
    pending = 0;
    return 0;
}
static bool appletProcessMessage(u32 message);
static void svcSleepThread(int ns);
static unsigned shutdown_requests;
static void artemis_begin_shutdown(void) {
    assert(!dispatching);
    ++shutdown_requests;
}
#include "lifecycle.h"

bool artemis_lifecycle_notify(u32 batch) {
    assert(!dispatching);
    ++notifications;
    assert(!!(batch & KeepStream) == (playing && !ARTEMIS_END_STREAM_ON_FOCUS_LOSS));
    bool stop = (batch & (EventBackground | EventResume)) != 0;
    if (stop) ++stopped;
    return stop;
}
static bool appletProcessMessage(u32 message) {
    dispatching = true;
    if (message & EventBackground) {
        fake_focus = AppletFocusState_Background;
        on_applet_event(AppletHookType_OnFocusState, NULL);
    }
    if (message & EventLibraryApplet) {
        fake_focus = AppletFocusState_OutOfFocus;
        on_applet_event(AppletHookType_OnFocusState, NULL);
    }
    if (message & EventResume) {
        fake_focus = AppletFocusState_InFocus;
        on_applet_event(AppletHookType_OnResume, NULL);
    }
    if (message & EventExit) on_applet_event(AppletHookType_OnExitRequest, NULL);
    dispatching = false;
    return true;
}
static void svcSleepThread(int ns) {
    assert(ns > 0 && ++waits <= 2);
    assert(stopped == (exiting ? 4u : 1u)); // stop precedes the first wait
    pending = exiting ? EventExit : EventResume;
}
int main(void) {
    artemis_lifecycle_begin();
    pending = EventBackground;
    assert(artemis_keyboard_status() == 0); // nested poll
    assert(waits == 1 && notifications == 1 && interruptions == 1);
    assert((artemis_lifecycle_poll() & ~(u32)KeepStream) == EventBackground);
    assert(!(artemis_lifecycle_poll() & ~(u32)KeepStream));
    events = EventLibraryApplet; // nested keyboard already returned to foreground
    assert(artemis_keyboard_status() == 1);
    assert(stopped == 1);
    pending = EventResume;
    assert(artemis_lifecycle_poll() & EventBackground);
    pending = EventLibraryApplet | EventResume;
    assert(artemis_lifecycle_poll() & EventBackground);
    assert(stopped == 3);
    artemis_lifecycle_end();
    artemis_lifecycle_begin();
    assert(!(artemis_lifecycle_poll() & ~(u32)KeepStream));
    u32 before = updates;
    assert(!shutdown_requests);
    exiting = true;
    pending = EventBackground;
    assert(artemis_lifecycle_poll() & EventExit);
    assert(shutdown_requests == 1);
    assert(!artemis_stream_tick() && updates == before);
    assert(artemis_keyboard_status() == -2);
    artemis_lifecycle_end();
    return 0;
}
