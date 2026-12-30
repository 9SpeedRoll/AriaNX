#include <switch.h>
#include <stdatomic.h>
#include <string.h>

// libnx opens the default window before main. Borrow its display identity
// rather than trying to open a second display in the same VI session.
static ViDisplay display;
static ViDisplay *owner;
Result __real_viOpenDisplay(const char *, ViDisplay *);
Result __wrap_viOpenDisplay(const char *name, ViDisplay *out) {
    Result rc = __real_viOpenDisplay(name, out);
    if (R_SUCCEEDED(rc) && !owner && !strcmp(name, "Default")) {
        display = *out;
        owner = out;
    }
    return rc;
}

static Thread observer;
static Event pulse;
static atomic_bool stopping;
static _Atomic uint64_t anchor;
static _Atomic uint64_t period_ns;
static bool running;
static bool subscribed;
void ar_clock_stop(void);
Result __real_viCloseDisplay(ViDisplay *);
Result __wrap_viCloseDisplay(ViDisplay *out) {
    if (out == owner && owner) {
        ar_clock_stop();
        if (subscribed) eventClose(&pulse);
        subscribed = false;
        owner = NULL;
    }
    return __real_viCloseDisplay(out);
}

// No rendering, decoder or input resources are touched on this thread.
// Reacquire phase after missed pulses, suspend and mode changes.
static void observe(void *unused) {
    (void)unused;
    uint64_t previous = 0;
    uint64_t span = 0;
    unsigned intervals = 0;
    unsigned stable = 0;
    unsigned suspect = 0;
    while (!atomic_load(&stopping)) {
        Result rc = eventWait(&pulse, 40000000ULL);
        uint64_t tick = armGetSystemTick();
        if (R_FAILED(rc)) {
            atomic_store(&anchor, 0);
            atomic_store(&period_ns, 0);
            intervals = 0;
            span = 0;
            if (R_VALUE(rc) != KERNELRESULT(TimedOut)) break;
            suspect = 0;
            previous = 0;
            stable = 0;
            continue;
        }
        if (!pulse.autoclear && R_FAILED(eventClear(&pulse))) break;
        uint64_t ns = armTicksToNs(tick - previous);
        // Keep the last good anchor across one outlier. Accept the next
        // pulse only when it returns to the original two-period phase.
        uint64_t expected = suspect ? 33333333 : 16666667;
        if (previous && ns >= expected-460000 && ns <= expected+460000) {
            if (stable < 6) stable++;
            // Average VI pulses over about two seconds so wake jitter does
            // not obscure the 16.7 us difference between 59.94 and 60 Hz.
            // A recovered outlier spans two refreshes, not one long frame.
            span += ns;
            intervals += suspect ? 2 : 1;
            if (intervals >= 120) {
                atomic_store(&period_ns, span / intervals);
                intervals = 0;
                span = 0;
            }
        } else if (stable == 6 && !suspect) {
            suspect = 1;
            continue;
        } else {
            stable = 0;
            intervals = 0;
            span = 0;
            atomic_store(&period_ns, 0);
        }
        suspect = 0;
        previous = tick;
        atomic_store(&anchor, stable == 6 ? tick : 0);
    }
    atomic_store(&anchor, 0);
    atomic_store(&period_ns, 0);
}

bool ar_clock_start(void) {
    if (running || !owner) return false;
    if (!subscribed) {
        if (R_FAILED(viGetDisplayVsyncEvent(&display, &pulse))) return false;
        subscribed = true;
    }
    atomic_store(&stopping, false);
    atomic_store(&anchor, 0);
    if (R_SUCCEEDED(threadCreate(&observer, observe, NULL, NULL, 0x8000, 0x2b, -2))) {
        if (R_SUCCEEDED(threadStart(&observer))) {
            running = true;
            return true;
        }
        threadClose(&observer);
    }
    return false;
}

uint64_t ar_clock_period_ns(void) {
    return atomic_load(&period_ns);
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
    running = false;
}
