// Exercise the same ownership code as the Switch client with a recording
// libnx shim. Build as C11 and run on the host, without an SDK or a GPU.
#include <assert.h>
#include <stdbool.h>
#include <stddef.h>

typedef struct { bool consoleInitialised; } PrintConsole;
typedef struct { int id; } devoptab_t;
enum { STD_OUT = 0, EventExit = 1 };
static const devoptab_t boot = {1}, text = {2}, debug = {3};
static const devoptab_t* devoptab_list[] = {&boot};
static unsigned events, inits, updates;
static PrintConsole instance;

static PrintConsole* consoleInit(PrintConsole* p) {
    assert(!p && !instance.consoleInitialised);
    if (!inits++)
        devoptab_list[STD_OUT] = &text;
    instance.consoleInitialised = true;
    return &instance;
}

static void consoleExit(PrintConsole* p) {
    assert(p == &instance && p->consoleInitialised);
    p->consoleInitialised = false;
    // Like libnx, keep the stdout hook installed.
}

static void consoleUpdate(PrintConsole* p) {
    assert(p == &instance && p->consoleInitialised);
    ++updates;
}

#include "window-owner.h"

static void poll_graphics(void) {
    update_console();
    assert(!artemis_console_ready() && updates == 1 && inits == 1);
}

static void sessions(bool fallback, bool animated, bool redirected) {
    // Independent app boot.
    events = inits = updates = 0;
    window_state = TextFallback;
    boot_stdout = console_stdout = NULL;
    devoptab_list[STD_OUT] = &boot;
    assert(open_console());
    update_console();
    if (redirected)
        devoptab_list[STD_OUT] = &debug;
    if (!fallback)
        assert(artemis_claim_window()); // initial browser
    for (unsigned i = 0; i < 3; ++i) {
        artemis_use_graphics();
        assert(devoptab_list[STD_OUT] == (redirected ? &debug : &boot));
        poll_graphics();
        if (i || !fallback) {
            assert(!artemis_window_available());
            if (animated) {
                // Keep the menu window until first video or cancellation.
                assert(!artemis_claim_window());
                poll_graphics();
            }
            assert(artemis_release_window());
        }
        assert(!open_console() && !artemis_release_window());
        // First session, relaunch, then cancellation before first frame.
        for (unsigned draw = 0; i < 2 && draw < 20; ++draw) {
            assert(artemis_window_available() && artemis_claim_window());
            assert(!artemis_claim_window());
            poll_graphics();
            assert(artemis_release_window());
            poll_graphics();
        }
        assert(artemis_window_available() && artemis_claim_window()); // browser
        poll_graphics();
    }
    // Timeout. The owner remains held, even on another launch attempt.
    assert(artemis_release_window() && artemis_claim_window());
    artemis_use_graphics();
    assert(!artemis_window_available() && !artemis_claim_window());
    poll_graphics();
    events = EventExit;
    assert(!artemis_release_window());
    assert(!artemis_claim_window());
    poll_graphics();
}

int main(void) {
    for (int i = 0; i < 8; ++i)
        sessions(i & 1, i & 2, i & 4);
    return 0;
}
