#include <switch.h>
#include <stdatomic.h>
#include <string.h>

// libnx opens the default window before main. Borrow its display identity
// rather than trying to open a second display in the same VI session.
static ViDisplay display;
static bool captured;
Result __real_viOpenDisplay(const char *, ViDisplay *);
Result __wrap_viOpenDisplay(const char *name, ViDisplay *out) {
    Result rc = __real_viOpenDisplay(name, out);
    if (R_SUCCEEDED(rc) && !captured && !strcmp(name, "Default")) {
        display = *out;
        captured = true;
    }
    return rc;
}

static Thread observer;
static Event pulse;
static atomic_bool stopping;
static _Atomic uint64_t anchor;
static bool running;

// No rendering, decoder or input resources are touched on this thread.
// Reacquire phase after missed pulses, suspend and mode changes.
static void observe(void *unused) {
    (void)unused;
    uint64_t previous = 0;
    unsigned stable = 0;
    while (!atomic_load(&stopping)) {
        Result rc = eventWait(&pulse, 40000000ULL);
        uint64_t tick = armGetSystemTick();
        if (R_FAILED(rc)) {
            atomic_store(&anchor, 0);
            if (R_VALUE(rc) != KERNELRESULT(TimedOut)) break;
            previous = 0;
            stable = 0;
            continue;
        }
        if (!pulse.autoclear && R_FAILED(eventClear(&pulse))) break;
        uint64_t ns = armTicksToNs(tick - previous);
        if (!previous || ns < 16200000 || ns > 17130000) stable = 0;
        else if (stable < 6) stable++;
        previous = tick;
        atomic_store(&anchor, stable == 6 ? tick : 0);
    }
    atomic_store(&anchor, 0);
}

bool ar_clock_start(void) {
    if (running || !captured || R_FAILED(viGetDisplayVsyncEvent(&display, &pulse))) return false;
    atomic_store(&stopping, false);
    atomic_store(&anchor, 0);
    if (R_SUCCEEDED(threadCreate(&observer, observe, NULL, NULL, 0x8000, 0x2b, -2))) {
        if (R_SUCCEEDED(threadStart(&observer))) {
            running = true;
            return true;
        }
        threadClose(&observer);
    }
    eventClose(&pulse);
    return false;
}

uint64_t ar_clock_age_ns(void) {
    uint64_t tick = atomic_load(&anchor);
    return tick ? armTicksToNs(armGetSystemTick() - tick) : UINT64_MAX;
}

void ar_clock_stop(void) {
    if (!running) return;
    atomic_store(&stopping, true);
    threadWaitForExit(&observer);
    threadClose(&observer);
    eventClose(&pulse);
    running = false;
}
