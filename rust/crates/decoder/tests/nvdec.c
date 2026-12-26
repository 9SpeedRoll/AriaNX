// Host simulation of the Switch wrappers. Time is in microseconds and
// deliberately advances only inside the scripted operations.
#include <assert.h>
#include <stdint.h>
#include <stdatomic.h>
#include <string.h>

typedef struct { uint32_t clock; } AVNVTegraChannel;
typedef struct { int unused; } AVHWDeviceContext;
static uint64_t now;
static uint64_t armGetSystemTick(void) { return now; }
static uint64_t armTicksToNs(uint64_t ticks) { return ticks * 1000; }
_Atomic uint32_t ariaNetworkSession;
#include "../native/nvdec.h"

static AVHWDeviceContext context;
static AVNVTegraChannel channel, other;
static int updates, waits, wait_error, dfs_error;

int __real_av_nvtegra_syncpt_wait(AVNVTegraChannel *c, uint32_t threshold, int32_t timeout) {
    assert(c == &channel && threshold == 93 && timeout == -1);
    ++waits;
    now += 1750;
    return wait_error;
}

int __real_av_nvtegra_dfs_update(AVHWDeviceContext *ctx, AVNVTegraChannel *c, int bytes, int cycles) {
    assert(ctx == &context && bytes == 20000 && cycles == 1200);
    c->clock = 100000000;
    ++updates;
    now += 540;
    return dfs_error;
}

static void picture(NvdecProbe *probe) {
    nv_current = probe;
    nv_begin(probe);
    now += 100;
    assert(__wrap_av_nvtegra_syncpt_wait(&channel, 93, -1) == wait_error);
    if (!wait_error)
        assert(__wrap_av_nvtegra_dfs_update(&context, &channel, 20000, 1200) == dfs_error);
    nv_send_done(probe, wait_error || dfs_error ? -1 : 0);
    now += 17;
    nv_receive_done(probe, 0);
    now += 35;
    nv_receive_done(probe, -1); // trailing EAGAIN must not move the timestamp
    nv_current = NULL;
}

static void unavailable(NvdecProbe *p) {
    uint32_t row[NV_FIELDS] = {0};
    nv_sample(p, row, NV_FIELDS);
    for (unsigned i = 0; i < NV_FIELDS; ++i) assert(!row[i]);
}

int main(void) {
    NvdecProbe p = { .channel = &channel, .mode = NV_AUTO };
    picture(&p);
    assert(waits == 1 && updates == 1);
    unavailable(&p);
    atomic_store(&ariaNetworkSession, 1);
    channel.clock = 200000000;
    picture(&p);
    uint32_t sample[NV_FIELDS] = {0};
    nv_sample(&p, sample, NV_FIELDS - 1);
    assert(!sample[0]);
    nv_sample(&p, sample, NV_FIELDS);
    uint32_t expected[] = {NV_AUTO, 1750, 540, 1200, 200000000, 100000000, 2390, 2407};
    assert(!memcmp(sample, expected, sizeof(sample)));
    nv_receive_done(&p, 0);
    unavailable(&p); // multiple pictures
    picture(&p);
    atomic_store(&ariaNetworkSession, 2);
    unavailable(&p); // restart
    dfs_error = -7;
    picture(&p);
    unavailable(&p);
    dfs_error = 0;
    p.mode = NV_STARTUP;
    wait_error = -3;
    picture(&p);
    unavailable(&p);
    wait_error = 0;
    channel.clock = 200000000;
    picture(&p);
    nv_sample(&p, sample, NV_FIELDS);
    assert(sample[0] == NV_STARTUP && sample[1] == 1750 && sample[2] == 0);
    assert(sample[4] == sample[5] && sample[7] == 1867 && waits == 6 && updates == 4);
    atomic_store(&ariaNetworkSession, 0);
    picture(&p);
    assert(waits == 7 && updates == 4);
    unavailable(&p);
    // Neither unrelated channels nor calls outside the worker are intercepted.
    nv_current = &p;
    __wrap_av_nvtegra_dfs_update(&context, &other, 20000, 1200);
    nv_current = NULL;
    __wrap_av_nvtegra_dfs_update(&context, &channel, 20000, 1200);
    assert(updates == 6);
    atomic_store(&ariaNetworkSession, 3);
    channel.clock = 0;
    picture(&p);
    picture(&p);
    nv_sample(&p, sample, NV_FIELDS);
    assert(sample[0] == NV_FALLBACK && waits == 9 && updates == 8);
    return 0;
}
