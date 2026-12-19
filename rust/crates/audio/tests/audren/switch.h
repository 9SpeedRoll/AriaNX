// Desktop-only stand-in for the libnx calls made by native/audren.c.
// No device access. Use actual C11 threads to exercise the command channel.
#pragma once
#include <assert.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <threads.h>

typedef uint8_t u8;
typedef uint32_t u32;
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
#define R_FAILED(rc) ((rc) != 0)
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
typedef struct { AudioDriverWaveBuf *active; u32 played; } AudioDriver;
enum { AudioDriverWaveBufState_Free, AudioDriverWaveBufState_Done, Playing };
enum { AudioRendererOutputRate_48kHz, AUDREN_MEMPOOL_ALIGNMENT = 4096 };
#define memalign(alignment, bytes) malloc(bytes)
static thrd_t owner;
static AudioDriver *current;
static bool fail_init;
static int closed;
#define on_owner() assert(thrd_equal(owner, thrd_current()))
#define audrenInitialize(config) (owner = thrd_current(), fail_init)
#define audrvCreate(d, ...) (current = (d), 0)
#define audrvMemPoolAdd(...) 0
#define audrvMemPoolAttach(...) true
#define audrvDeviceSinkAdd(...) 0
#define audrenStartAudioRenderer() 0
#define audrvVoiceInit(...) true
#define audrvVoiceSetDestinationMix(...) on_owner()
#define audrvVoiceSetMixFactor(...) on_owner()
#define audrvVoiceStart(...) on_owner()
#define audrvUpdate(...) (on_owner(),0)
#define audrvVoiceGetPlayedSampleCount(d, id) ((d)->played)
#define audrvVoiceIsPlaying(d, id) ((d)->active != NULL)
#define armDCacheFlush(...) on_owner()
#define audrenStopAudioRenderer() on_owner()
#define audrvClose(...) on_owner()
#define audrenExit() (on_owner(), ++closed)
static bool audrvVoiceAddWaveBuf(AudioDriver *d, int id, AudioDriverWaveBuf *wave) {
    on_owner();
    assert(id == 0 && ((s16 *)wave->data_raw)[wave->start_sample_offset * 2] == 42);
    wave->state = Playing;
    d->active = wave;
    return true;
}
static void audrvVoiceStop(AudioDriver *d, int id) {
    on_owner();
    assert(id == 0);
    if (d->active) d->active->state = AudioDriverWaveBufState_Done;
    d->active = NULL;
    d->played = 0;
}
// Simulate the most recent buffer draining during a frame wait.
#define audrenGetFrameEvent() current
static void eventWait(AudioDriver *d, uint64_t timeout) {
    on_owner();
    assert(timeout == 5000000 && d->active);
    d->active->state = AudioDriverWaveBufState_Done;
    d->active = NULL;
    d->played += 600;
}
