// Included once in the Switch decoder shim. The pinned FFmpeg calls both
// functions synchronously on its single hardware worker, under codec_mutex.
// Linker wrapping keeps the FFmpeg archives and their C++ users unchanged.
#pragma once
#include <stdint.h>
#include <stdbool.h>
#include <stdatomic.h>
#ifdef __SWITCH__
#include <libavutil/hwcontext_nvtegra.h>
#endif

extern _Atomic uint32_t ariaNetworkSession;
extern int __real_av_nvtegra_syncpt_wait(AVNVTegraChannel *, uint32_t, int32_t);
extern int __real_av_nvtegra_dfs_update(AVHWDeviceContext *, AVNVTegraChannel *, int, int);

enum { NV_AUTO = 1, NV_STARTUP, NV_FALLBACK, NV_FIELDS = 8 };
typedef struct {
    AVNVTegraChannel *channel;
    unsigned mode;
    uint32_t session;
    unsigned waits, updates, outputs;
    uint64_t start, accepted, output, wait, dfs;
    uint32_t cycles, before, after;
} NvdecProbe;

// Only valid during a serialized codec call. No pointer to the frame or
// decoder is retained by the wrappers outside that scope.
static NvdecProbe *nv_current;

static void nv_begin(NvdecProbe *p) {
    if (!p->channel) return;
    p->session = atomic_load_explicit(&ariaNetworkSession, memory_order_relaxed);
    if (p->session) {
        p->waits = p->updates = p->outputs = 0;
        p->start = armGetSystemTick();
    }
}

static void nv_send_done(NvdecProbe *p, int result) {
    if (result != 0) p->session = 0;
    if (p->session) p->accepted = armGetSystemTick();
}

static void nv_receive_done(NvdecProbe *p, int result) {
    if (p->session && result == 0) {
        ++p->outputs;
        p->output = armGetSystemTick();
    }
}

// The syncpoint is mandatory in both modes. This is elapsed time inside
// the wait, which can overlap scheduling and excludes work before the wait.
int __wrap_av_nvtegra_syncpt_wait(AVNVTegraChannel *channel, uint32_t threshold, int32_t timeout) {
    NvdecProbe *p = nv_current;
    if (!p || !p->session || p->channel != channel)
        return __real_av_nvtegra_syncpt_wait(channel, threshold, timeout);
    uint64_t start = armGetSystemTick();
    int result = __real_av_nvtegra_syncpt_wait(channel, threshold, timeout);
    p->wait = armGetSystemTick() - start;
    if (result < 0) p->session = 0;
    ++p->waits;
    return result;
}

int __wrap_av_nvtegra_dfs_update(AVHWDeviceContext *ctx, AVNVTegraChannel *channel,
                                 int bytes, int cycles) {
    NvdecProbe *p = nv_current;
    if (!p || p->channel != channel)
        return __real_av_nvtegra_dfs_update(ctx, channel, bytes, cycles);
    // Explicit HEVC experiment only. Keep the existing request made by
    // dfs_init, never issue a custom rate. If the initial readback was
    // unavailable, use normal scaling for the rest of this decoder's life.
    if (p->mode == NV_STARTUP && !channel->clock) p->mode = NV_FALLBACK;
    if (!p->session && p->mode != NV_STARTUP)
        return __real_av_nvtegra_dfs_update(ctx, channel, bytes, cycles);
    uint32_t before = channel->clock;
    int result = 0;
    if (p->mode != NV_STARTUP) {
        uint64_t start = armGetSystemTick();
        result = __real_av_nvtegra_dfs_update(ctx, channel, bytes, cycles);
        p->dfs = armGetSystemTick() - start;
    } else {
        p->dfs = 0;
    }
    if (p->session) {
        p->cycles = cycles > 0 ? (uint32_t)cycles : 0;
        p->before = before;
        p->after = channel->clock;
        ++p->updates;
        if (result < 0) p->session = 0;
    }
    return result;
}

static uint32_t nv_us(uint64_t ticks) {
    return (uint32_t)(armTicksToNs(ticks) / 1000);
}

// Rust supplies a zeroed array and filters drains, retries and PTS mismatches.
// Leave mode zero on ambiguous input or across capture boundaries.
static void nv_sample(const NvdecProbe *p, uint32_t *out, unsigned width) {
    if (!p->session || width != NV_FIELDS || p->waits != 1 || p->updates != 1 ||
        p->outputs != 1 || p->session != atomic_load_explicit(&ariaNetworkSession, memory_order_relaxed))
        return;
    out[0] = p->mode;
    out[1] = nv_us(p->wait);
    out[2] = nv_us(p->dfs);
    out[3] = p->cycles;
    out[4] = p->before;
    out[5] = p->after;
    out[6] = nv_us(p->accepted - p->start);
    out[7] = nv_us(p->output - p->start);
}
