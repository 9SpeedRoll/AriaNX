#include <switch.h>
#include <errno.h>
#include <netinet/in.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#ifndef ARTEMIS_RELAY
#include "browser-pad.h"
#include "stream-sockets.h"
#endif

extern int artemis_main(int argc, const char* const* argv);
#ifdef ARTEMIS_CLIENT
#include "nbx.h"
extern bool artemis_finish_network(void);
#include "forwarder-exit.h"

// libnx reads this during appletExit(). Mode 1 requests a normal
// application exit via ISelfController even for an NRO. Keep the default
// loader return for hbmenu, updater relaunches and non-forwarder launches.
extern u32 __nx_applet_exit_mode;

void artemis_user_exit(void) {
    u64 id = 0;
    if (appletGetAppletType() == AppletType_Application &&
        R_SUCCEEDED(svcGetInfo(&id, InfoType_ProgramId, CUR_PROCESS_HANDLE, 0)) &&
        sphaira_home_forwarder(id, envGetLoaderInfo(), envGetLoaderInfoSize()))
        __nx_applet_exit_mode = 1;
}
#endif

// Keep IPC requests bounded. Never substitute pseudo-random data on service failure.
bool artemis_csrng(uint8_t* dest, size_t len) {
    if (R_FAILED(csrngInitialize()))
        return false;
    while (len) {
        size_t chunk = len < 4096 ? len : 4096;
        if (R_FAILED(csrngGetRandomBytes(dest, chunk)))
            break;
        dest += chunk;
        len -= chunk;
    }
    csrngExit();
    return len == 0;
}

// Horizon's Rust std calls these POSIX entries when hashing map keys and
// configuring worker stacks. They are absent from devkitA64 newlib.
ssize_t getrandom(void* dest, size_t len, unsigned int flags) {
    if (flags || len > (size_t)PTRDIFF_MAX) {
        errno = EINVAL;
        return -1;
    }
    if (!len || artemis_csrng(dest, len))
        return (ssize_t)len;
    errno = EIO;
    return -1;
}

long sysconf(int key) {
    if (key == _SC_PAGESIZE)
        return 4096;
    if (key == _SC_THREAD_STACK_MIN)
        return 16384;
    if (key == _SC_NPROCESSORS_ONLN || key == _SC_NPROCESSORS_CONF)
        return 3;
    errno = EINVAL;
    return -1;
}

#ifdef ARTEMIS_RELAY
extern bool aria_relay(const char* name);

int main(int argc, char** argv) {
    if (argc == 1 && argv && aria_relay(argv[0]))
        return EXIT_SUCCESS;
    if (consoleInit(NULL)) {
        puts("Could not open the AriaNX shortcut.\n"
             "Check switch/AriaNX/AriaNX.nro and the hbmenu loader.");
        for (int i = 0; i < 180 && appletMainLoop(); ++i)
            consoleUpdate(NULL);
        consoleExit(NULL);
    }
    return EXIT_FAILURE;
}
#else
static BrowserPad browser_pad;
static PrintConsole* console;
// Only the main thread changes the owner. During a diagnostic handoff
// the window can be free without a libnx text framebuffer attached.
static bool direct_handoff, window_free;

bool artemis_docked(void) {
    return appletGetOperationMode() == AppletOperationMode_Console;
}

// Defaults mirror the full-memory Switch client. Each optimization is local
// to the process and can be compiled out independently. No clock changes.
#ifndef ARTEMIS_END_STREAM_ON_FOCUS_LOSS
#define ARTEMIS_END_STREAM_ON_FOCUS_LOSS 1
#endif
#ifndef ARTEMIS_SWITCH_RECORDING
#define ARTEMIS_SWITCH_RECORDING 1
#endif
#ifndef ARTEMIS_SWITCH_WIFI_PRIORITY
#define ARTEMIS_SWITCH_WIFI_PRIORITY 1
#endif
#ifndef ARTEMIS_SWITCH_UI_PRIORITY
#define ARTEMIS_SWITCH_UI_PRIORITY 1
#endif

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

// Application-scoped short presses only. Long HOME and long Capture remain
// available to the OS. These calls run on the applet thread, never in a hook.
static bool capture_redirected, capture_pressed, home_open, home_redirected;
static bool restore_pending;

static bool shortcut_foreground(void) {
    return playing && !(events & EventExit) &&
           appletGetFocusState() == AppletFocusState_InFocus;
}

// The applet's media flag suppresses idle dimming and automatic sleep for
// this stream. It does not change system preferences or lock manual sleep.
static bool media_playback;

bool artemis_media_playback(bool enabled) {
    if (media_playback == enabled)
        return true;
    if (R_FAILED(appletSetMediaPlaybackState(enabled)))
        return false;
    media_playback = enabled;
    return true;
}

void artemis_playback_activity(void) {
    // Fall back to periodic foreground idle reports only if activation failed.
    if (!media_playback && shortcut_foreground() && hosversionAtLeast(2, 0, 0))
        appletReportUserIsActive();
}

void artemis_release_home(void) {
    if (home_redirected && R_SUCCEEDED(appletEndBlockingHomeButton()))
        home_redirected = false;
    if (home_open) {
        hidsysExit();
        home_open = false;
    }
    if (home_redirected)
        restore_pending = true;
}

void artemis_release_shortcuts(void) {
    artemis_release_home();
    capture_pressed = false;
    if (capture_redirected &&
        R_SUCCEEDED(appletSetRequiresCaptureButtonShortPressedMessage(false)))
        capture_redirected = false;
    // Retry failed restores at the next applet poll and during teardown.
    restore_pending = home_redirected || capture_redirected;
}

// 0 = unsupported, 1 = ready, 2 = short press.
u32 artemis_capture_short(void) {
    if (!shortcut_foreground() || restore_pending || !hosversionAtLeast(3, 0, 0))
        return 0;
    if (!capture_redirected) {
        if (R_FAILED(appletSetRequiresCaptureButtonShortPressedMessage(true)))
            return 0;
        capture_redirected = true;
    }
    bool pressed = capture_pressed;
    capture_pressed = false;
    return pressed ? 2 : 1;
}

// 0 = unsupported, bit 0 = service open, 1 = fresh data available,
// 2 = button held, 3 = short HOME redirected. Rust checks sample progression.
u32 artemis_home_sample(u64* number) {
    if (!shortcut_foreground() || restore_pending)
        return 0;
    if (!home_open) {
        if (R_FAILED(hidsysInitialize()))
            return 0;
        if (R_FAILED(hidsysActivateHomeButton())) {
            hidsysExit();
            return 0;
        }
        home_open = true;
    }
    HidHomeButtonState state;
    u32 flags = 1 | (home_redirected ? 8 : 0);
    if (hidGetHomeButtonStates(&state, 1)) {
        *number = state.sampling_number;
        flags |= 2 | (state.buttons ? 4 : 0);
    }
    return flags;
}

bool artemis_redirect_home(void) {
    if (!shortcut_foreground() || restore_pending || !home_open)
        return false;
    // Short presses only. Never block the long-press system menu.
    if (!home_redirected)
        home_redirected = R_SUCCEEDED(appletBeginBlockingHomeButton(0));
    return home_redirected;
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
        artemis_release_shortcuts();
        svcSleepThread(16 * 1000 * 1000);
    }
    u32 batch = events;
    events &= EventExit;
    if (batch & (EventBackground | EventLibraryApplet | EventResume))
        browser_pad_interrupt(&browser_pad);
    // The software keyboard drains browser input before returning. Preserve
    // a real HOME/sleep event across that nested poll until the stream sees it.
    if (playing && (batch & EventBackground))
        background_pending = true;
    if (!(batch & EventExit) && !direct_handoff && console)
        consoleUpdate(console);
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

bool artemis_stream_tick(void) {
    return !(pump_events() & EventExit);
}

// Keep IP and profile checks in one nifm session. Only the opaque profile
// identifier leaves this function. Some firmware/services may omit it.
bool artemis_browser_network(uint8_t* ip, uint8_t* mask, uint8_t* gateway, uint8_t* uuid) {
    if (R_FAILED(nifmInitialize(NifmServiceType_User))) return false;
    uint32_t address, subnet, router;
    Result rc = nifmGetCurrentIpConfigInfo(&address, &subnet, gateway ? &router : NULL, NULL, NULL);
    if (R_SUCCEEDED(rc) && uuid) {
        NifmNetworkProfileData profile;
        _Static_assert(sizeof(profile.uuid) == 16, "Unexpected nifm profile UUID size");
        if (R_SUCCEEDED(nifmGetCurrentNetworkProfile(&profile)))
            memcpy(uuid, &profile.uuid, sizeof(profile.uuid));
        else
            memset(uuid, 0, sizeof(profile.uuid));
        // Do not retain any other profile fields on the stack.
        volatile uint8_t* bytes = (volatile uint8_t*)&profile;
        for (size_t i = 0; i < sizeof(profile); i++) bytes[i] = 0;
    }
    nifmExit();
    if (R_FAILED(rc)) return false;
    memcpy(ip, &address, sizeof(address));
    memcpy(mask, &subnet, sizeof(subnet));
    if (gateway) memcpy(gateway, &router, sizeof(router));
    return true;
}

// Transport users need only the IPv4 subnet. Avoid extra IPC on that path.
bool artemis_network(uint8_t* ip, uint8_t* mask) {
    return artemis_browser_network(ip, mask, NULL, NULL);
}

bool artemis_open_web(const char* url) {
    WebCommonConfig config;
    if (R_FAILED(webPageCreate(&config, url))) return false;
    Result rc = webConfigShow(&config, NULL);
    browser_pad_interrupt(&browser_pad);
    return R_SUCCEEDED(rc);
}

bool artemis_suspend_console(void) {
    if (direct_handoff && window_free) {
        window_free = false;
        return true;
    }
    if (!console)
        return false;
    consoleExit(console);
    console = NULL;
    return true;
}

bool artemis_console_ready(void) {
    return console && console->consoleInitialised;
}

bool artemis_window_available(void) {
    return direct_handoff ? window_free : artemis_console_ready();
}

// Called with the picker window still held, or a fallback console.
// A quarantined renderer never returns its slot, even during shutdown.
void artemis_begin_handoff(void) {
    window_free = console && artemis_suspend_console();
    direct_handoff = true;
}

void artemis_end_handoff(void) {
    direct_handoff = false;
    window_free = false;
}

bool artemis_resume_console(void) {
    if (direct_handoff) {
        window_free = true;
        return !(events & EventExit);
    }
    if (events & EventExit)
        return false;
    if (!console) {
        console = consoleInit(NULL);
        if (console && !console->consoleInitialised)
            console = NULL;
    }
    return artemis_console_ready();
}

bool artemis_host_keyboard(const char* title, const char* initial, char* out, size_t capacity) {
    SwkbdConfig keyboard;
    if (R_FAILED(swkbdCreate(&keyboard, 0)))
        return false;
    swkbdConfigMakePresetDefault(&keyboard);
    swkbdConfigSetHeaderText(&keyboard, title);
    if (strcmp(title, "Wake-on-LAN MAC (blank for Auto)") == 0) {
        swkbdConfigSetSubText(&keyboard, "12 hex digits, upper or lower case. Colons and hyphens are optional.");
        swkbdConfigSetGuideText(&keyboard, "AA:BB:CC:DD:EE:FF or AABBCCDDEEFF");
    }
    swkbdConfigSetInitialText(&keyboard, initial);
    swkbdConfigSetStringLenMax(&keyboard, 254);
    Result result = swkbdShow(&keyboard, out, capacity);
    swkbdClose(&keyboard);
    browser_pad_interrupt(&browser_pad);
    return R_SUCCEEDED(result);
}

uint64_t artemis_poll_browser(bool* cancel_touch) {
    u32 batch = pump_events();
    if (batch & EventExit)
        return UINT64_MAX;
    return browser_pad_poll(&browser_pad, cancel_touch);
}

#ifdef ARTEMIS_CLIENT
// Snapshot from the last browser poll. Never consume another edge.
uint64_t artemis_settings_held(void) {
    return browser_pad.player.held | browser_pad.handheld.held;
}
#endif

uint64_t artemis_poll_input(void) {
    return artemis_poll_browser(NULL);
}

// Both the probe and the client need a visible failure before entering Rust.
// Call only after the pad and console are available.
static int startup_error(void) {
    puts("\nPress B or + to close.");
    for (;;) {
        u64 buttons = artemis_poll_input();
        if (buttons == UINT64_MAX || (buttons & (HidNpadButton_B | HidNpadButton_Plus)))
            return EXIT_FAILURE;
        svcSleepThread(8 * 1000 * 1000);
    }
}

static int run_client(int argc, char** argv, AppletType type) {
    Result pad_result = browser_pad_open(&browser_pad);
    if (R_FAILED(pad_result)) {
        printf("AriaNX could not start controllers (0x%08X).\n", (unsigned)pad_result);
        // No pad is available to dismiss this error.
        for (unsigned i = 0; i < 180 && !(pump_events() & EventExit); ++i)
            svcSleepThread(16 * 1000 * 1000);
        return EXIT_FAILURE;
    }

    if (type != AppletType_Application && type != AppletType_SystemApplication) {
        puts("Applet mode is unsupported.\n\n"
             "Hold R while starting a game, then launch AriaNX from hbmenu.");
        return startup_error();
    }
    Result socket_result = open_stream_sockets();
    if (R_FAILED(socket_result)) {
        printf("AriaNX could not start the socket service (0x%08X).\n", (unsigned)socket_result);
        return startup_error();
    }

    if (type == AppletType_Application) {
        appletSetFocusHandlingMode(AppletFocusHandlingMode_SuspendHomeSleepNotify);
        appletSetRestartMessageEnabled(true);
#if ARTEMIS_SWITCH_RECORDING
        // Only on supported titles. libnx owns the transfer memory until exit.
        bool supported = false;
        if (hosversionAtLeast(4, 0, 0) &&
            R_SUCCEEDED(appletIsGamePlayRecordingSupported(&supported)) && supported)
            appletInitializeGamePlayRecording();
#endif
    }
#if ARTEMIS_SWITCH_WIFI_PRIORITY
    bool optimized = hosversionAtLeast(4, 0, 0) &&
                     R_SUCCEEDED(appletSetWirelessPriorityMode(AppletWirelessPriorityMode_OptimizedForWlan));
#endif
#if ARTEMIS_SWITCH_UI_PRIORITY
    // Prefer the first allowed core while keeping the entire original mask.
    // Never lower the priority of an already higher-priority thread.
    s32 core = -1, priority = -1;
    u64 mask = 0;
    bool moved = false;
    if (R_SUCCEEDED(svcGetThreadCoreMask(&core, &mask, CUR_THREAD_HANDLE)) &&
        mask && mask <= UINT32_MAX) {
        s32 preferred = __builtin_ctz((u32)mask);
        if (core != preferred)
            moved = R_SUCCEEDED(svcSetThreadCoreMask(CUR_THREAD_HANDLE, preferred, (u32)mask));
    }
    bool raised = R_SUCCEEDED(svcGetThreadPriority(&priority, CUR_THREAD_HANDLE)) &&
                  priority > 0x20 && R_SUCCEEDED(svcSetThreadPriority(CUR_THREAD_HANDLE, 0x20));
#endif

    // Only redirect stderr on netloader launches. Keep stdout on the Switch.
    int debug = __nxlink_host.s_addr ? nxlinkStdioForDebug() : -1;
    int status = artemis_main(argc, (const char* const*)argv);
    if (debug >= 0)
        close(debug);
#if ARTEMIS_SWITCH_UI_PRIORITY
    if (raised)
        svcSetThreadPriority(CUR_THREAD_HANDLE, (u32)priority);
    if (moved)
        svcSetThreadCoreMask(CUR_THREAD_HANDLE, core, (u32)mask);
#endif
#if ARTEMIS_SWITCH_WIFI_PRIORITY
    if (optimized)
        appletSetWirelessPriorityMode(AppletWirelessPriorityMode_Default);
#endif
#if defined(ARTEMIS_CLIENT) && defined(ARTEMIS_USB_PROBE)
    // The bulk worker owns loopback sockets after leaving the USB page.
    // Keep BSD available through cancellation and the last relay drop.
    extern bool artemis_usb_finish(void);
    if (!artemis_usb_finish())
        svcExitProcess();
#endif
    socketExit();
    return status;
}

int main(int argc, char** argv) {
    if (!artemis_resume_console())
        return EXIT_FAILURE;
    AppletType type = appletGetAppletType();
    AppletHookCookie hook = {0};
    appletHook(&hook, on_applet_event, NULL);
    // Delay forced exit while Rust joins workers and retires GPU resources.
    // The OS still enforces a 15-second limit after an exit request.
    bool locked = R_SUCCEEDED(appletLockExit());
    int status = run_client(argc, argv, type);
    browser_pad_close(&browser_pad);
    artemis_release_shortcuts();
    appletUnhook(&hook);
    artemis_suspend_console();
#ifdef ARTEMIS_CLIENT
    // An NRO cannot return to hbmenu with a thread still executing its code.
    // Only a stuck service call at final app exit requires ending the process.
    if (!artemis_finish_network())
        svcExitProcess();
#endif
    if (locked)
        appletUnlockExit();
    return status;
}
#endif
