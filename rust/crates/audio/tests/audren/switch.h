// Desktop-only stand-in for the libnx calls made by native/audren.c.
// No device access. Use actual C11 threads to exercise the command channel.
#pragma once
#include <assert.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <threads.h>
#include <time.h>
#include <stdatomic.h>

typedef uint8_t u8;
typedef uint32_t u32;
typedef uint64_t u64;
static u64 ticks = 1;
#define armGetSystemTick() ticks
#define armTicksToNs(t) (t)
typedef int16_t s16;
typedef mtx_t Mutex;
typedef cnd_t CondVar;
typedef struct { thrd_t id; void (*run)(void *); void *arg; } Thread;
#define mutexInit(m) mtx_init(m, mtx_plain)
#define mutexLock mtx_lock
#define mutexUnlock mtx_unlock
#define condvarInit cnd_init
#define condvarWait cnd_wait
#define condvarWakeOne cnd_signal
typedef u32 Result;
#define R_FAILED(rc) ((rc) != 0)
#define R_SUCCEEDED(rc) ((rc) == 0)
#define R_VALUE(rc) ((rc) & 0x3fffff)
#define KERNELRESULT(name) KernelError_##name
enum { KernelError_TimedOut = 0xea01, KernelError_InvalidHandle = 0xe401 };
#define threadCreate(t, entry, data, ...) ((t)->run = (entry), (t)->arg = (data), 0)
static int run_thread(void *arg) {
    Thread *t = arg;
    t->run(t->arg);
    return 0;
}
#define threadStart(t) thrd_create(&(t)->id, run_thread, t)
#define threadWaitForExit(t) thrd_join((t)->id, NULL)
static void threadClose(Thread *thread);

typedef struct { int output_rate, num_voices, num_sinks, num_mix_objs, num_mix_buffers; } AudioRendererConfig;
typedef struct { void *data_raw; size_t size; int start_sample_offset, end_sample_offset, state; } AudioDriverWaveBuf;
typedef struct {
    AudioDriverWaveBuf *queued[5];
    unsigned count;
    u32 played;
} AudioDriver;
enum { AudioDriverWaveBufState_Free, AudioDriverWaveBufState_Done, Playing };
enum { AudioRendererOutputRate_48kHz, AUDREN_MEMPOOL_ALIGNMENT = 4096 };
#define memalign(alignment, bytes) malloc(bytes)
static thrd_t owner;
static AudioDriver *current;
static bool fail_init, fail_update, paused;
// Simulate a driver call that never returns until the test releases it.
static atomic_bool stall_update, release_update;
static unsigned stops;
static Result wait_result;
static atomic_int closed;
static Result condvarWaitTimeout(CondVar *cv, Mutex *mutex, u64 ns) {
    struct timespec deadline;
    timespec_get(&deadline, TIME_UTC);
    ns += deadline.tv_nsec;
    deadline.tv_sec += ns / 1000000000;
    deadline.tv_nsec = (long)(ns % 1000000000);
    return cnd_timedwait(cv, mutex, &deadline) == thrd_success ? 0 : KernelError_TimedOut;
}
#define on_owner() assert(thrd_equal(owner, thrd_current()))
#define audrenInitialize(config) ((void)(config), owner = thrd_current(), fail_init)
#define audrvCreate(d, ...) (current = (d), 0)
#define audrvMemPoolAdd(...) 0
#define audrvMemPoolAttach(...) true
static int sink_id;
#define audrvDeviceSinkAdd(d, name, channels, map) ((void)(map), sink_id)
static Result start_result;
#define audrenStartAudioRenderer() start_result
#define audrvVoiceInit(...) true
#define audrvVoiceSetDestinationMix(...) on_owner()
#define audrvVoiceSetMixFactor(...) on_owner()
#define audrvVoiceStart(...) on_owner()
static u32 advance;
static Result audrvUpdate(AudioDriver *d) {
    on_owner();
    if (stall_update) {
        while (!release_update) thrd_sleep(&(struct timespec){0, 1000000}, NULL);
    }
    d->played += advance;
    advance = 0;
    return fail_update;
}
#define audrvVoiceGetPlayedSampleCount(d, id) ((d)->played)
#define audrvVoiceIsPlaying(d, id) ((d)->count && !paused)
#define audrvVoiceIsPaused(d, id) ((d)->count && paused)
#define armDCacheFlush(...) on_owner()
#define audrenStopAudioRenderer() (on_owner(), assert(!current->count))
#define audrvClose(d) (on_owner(), assert(current == (d)), current = NULL)
#define audrenExit() (on_owner(), assert(!current), ++closed)
static bool audrvVoiceAddWaveBuf(AudioDriver *d, int id, AudioDriverWaveBuf *wave) {
    on_owner();
    assert(id == 0 && ((s16 *)wave->data_raw)[wave->start_sample_offset * 2] == 42);
    wave->state = Playing;
    assert(d->count < 5);
    d->queued[d->count++] = wave;
    return true;
}
static void audrvVoiceStop(AudioDriver *d, int id) {
    on_owner();
    assert(id == 0);
    ++stops;
    while (d->count) d->queued[--d->count]->state = AudioDriverWaveBufState_Done;
    d->played = 0;
}
// Simulate the oldest buffer draining during a frame wait.
#define audrenGetFrameEvent() current
static Result eventWait(AudioDriver *d, uint64_t timeout) {
    on_owner();
    assert(timeout == 5000000 && d->count);
    if (R_FAILED(wait_result)) return wait_result;
    d->queued[0]->state = AudioDriverWaveBufState_Done;
    --d->count;
    for (unsigned i = 0; i < d->count; ++i) d->queued[i] = d->queued[i + 1];
    d->played += 600;
    return 0;
}
