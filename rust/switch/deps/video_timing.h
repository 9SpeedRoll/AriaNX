#pragma once
#include <stdint.h>
#include <stdatomic.h>

#ifdef __SWITCH__
#include <switch/kernel/thread.h>
#include <switch/arm/counter.h>
static _Atomic uint32_t ariaRxThread, ariaDecodeThread;
// Registration runs once per thread, never on frame submission. These are
// borrowed kernel handles, queried by the heartbeat, never closed here.
void ariaRegisterDecoder(void) {
    atomic_store(&ariaDecodeThread, threadGetCurHandle());
}
static inline void ariaRegisterReceiver(void) {
    atomic_store(&ariaRxThread, threadGetCurHandle());
}
void ariaVideoThreads(uint32_t *out) {
    out[0] = atomic_load(&ariaRxThread);
    out[1] = atomic_load(&ariaDecodeThread);
}
static inline uint64_t ariaClock(void) { return armGetSystemTick(); }
static inline uint64_t ariaUs(uint64_t ticks) { return armTicksToNs(ticks) / 1000; }
#endif

// One video receiver and one diagnostic heartbeat. Pack count and microseconds
// together so an interval rollover cannot separate a sample from its duration.
// Bin ceilings: 16, 32, ... 524288 us, then overflow.
static _Atomic uint64_t ariaBins[2][17];
static _Atomic unsigned ariaTimeouts, ariaBytes, ariaRcvbuf, ariaMeasure;

static inline void ariaDuration(unsigned kind, uint64_t us) {
    if (us > UINT32_MAX) us = UINT32_MAX;
    // Ceiling power-of-two bin, including the exact upper boundary.
    unsigned bin = 0;
#if defined(__GNUC__)
    if (us > 16) bin = 28u - (unsigned)__builtin_clz((unsigned)us - 1);
    if (bin > 16) bin = 16;
#else
    while (bin < 16 && us > (16u << bin)) ++bin;
#endif
    atomic_fetch_add_explicit(&ariaBins[kind][bin], (UINT64_C(1) << 32) | us,
                              memory_order_relaxed);
}

// Called before starting a new stream, with the previous receiver stopped.
void ariaEnableTiming(unsigned enabled) {
#ifdef __SWITCH__
    atomic_store(&ariaRxThread, 0);
    atomic_store(&ariaDecodeThread, 0);
#endif
    for (unsigned k = 0; k < 2; ++k)
        for (unsigned b = 0; b < 17; ++b)
            atomic_store(&ariaBins[k][b], 0);
    atomic_store(&ariaTimeouts, 0);
    atomic_store(&ariaBytes, 0);
    atomic_store(&ariaRcvbuf, 0);
    atomic_store(&ariaMeasure, enabled);
}

void ariaTakeTiming(uint64_t *out) {
    for (unsigned k = 0; k < 2; ++k)
        for (unsigned b = 0; b < 17; ++b)
            *out++ = atomic_exchange_explicit(&ariaBins[k][b], 0, memory_order_relaxed);
    *out++ = atomic_exchange(&ariaTimeouts, 0);
    *out++ = atomic_exchange(&ariaBytes, 0);
    *out = atomic_load(&ariaRcvbuf);
}
