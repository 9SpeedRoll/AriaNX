// Keep libnx bitfields, inline driver operations and DMA allocation in C.
// Rust owns packet handling, mixing, buffering and the retry budget.
#include <switch.h>
#include <malloc.h>
#include <stdlib.h>
#include <string.h>

enum { FRAMES = 600, BUFFERS = 5, CHANNELS = 2, BLOCK = FRAMES * CHANNELS * sizeof(s16) };
enum { REQUEST_BUDGET_NS = 1000000000 };
typedef struct {
    AudioDriver driver;
    AudioDriverWaveBuf waves[BUFFERS];
    u8 *pool;
    u32 submitted, played;
    u64 busy_since, last_busy;
    bool initialized, created, started, voice, filled, retried;
} Device;

static void device_close(Device *d) {
    if (d->voice) {
        audrvVoiceStop(&d->driver, 0);
        audrvUpdate(&d->driver);
    }
    if (d->started) audrenStopAudioRenderer();
    if (d->created) audrvClose(&d->driver);
    if (d->initialized) audrenExit();
    // Only release the DMA pool once the renderer no longer references it.
    free(d->pool);
    free(d);
}

static Device *device_open(void) {
    static const AudioRendererConfig config = {
        .output_rate = AudioRendererOutputRate_48kHz,
        .num_voices = 24, .num_sinks = 1, .num_mix_objs = 1, .num_mix_buffers = 2,
    };
    static const u8 channels[CHANNELS] = {0, 1};
    Device *d = calloc(1, sizeof(*d));
    if (!d) return NULL;
    const size_t align = AUDREN_MEMPOOL_ALIGNMENT;
    const size_t size = (BUFFERS * BLOCK + align - 1) & ~(align - 1);
    d->pool = memalign(align, size);
    if (!d->pool || R_FAILED(audrenInitialize(&config))) goto fail;
    d->initialized = true;
    if (R_FAILED(audrvCreate(&d->driver, &config, CHANNELS))) goto fail;
    d->created = true;
    for (int i = 0; i < BUFFERS; ++i) {
        d->waves[i].data_raw = d->pool;
        d->waves[i].size = size;
        d->waves[i].start_sample_offset = i * FRAMES;
        d->waves[i].end_sample_offset = (i + 1) * FRAMES;
    }
    int id = audrvMemPoolAdd(&d->driver, d->pool, size);
    if (id < 0 || !audrvMemPoolAttach(&d->driver, id)) goto fail;
    if (audrvDeviceSinkAdd(&d->driver, AUDREN_DEFAULT_DEVICE_NAME, CHANNELS, channels) < 0) goto fail;
    if (R_FAILED(audrenStartAudioRenderer())) goto fail;
    d->started = true;
    if (!audrvVoiceInit(&d->driver, 0, CHANNELS, PcmFormat_Int16, 48000)) goto fail;
    d->voice = true;
    audrvVoiceSetDestinationMix(&d->driver, 0, AUDREN_FINAL_MIX_ID);
    for (int i = 0; i < CHANNELS; ++i)
        for (int j = 0; j < CHANNELS; ++j)
            audrvVoiceSetMixFactor(&d->driver, 0, i == j ? 1.0f : 0.0f, i, j);
    audrvVoiceStart(&d->driver, 0);
    if (R_FAILED(audrvUpdate(&d->driver))) goto fail;
    return d;
fail:
    device_close(d);
    return NULL;
}

static bool device_clear(Device *d) {
    audrvVoiceStop(&d->driver, 0);
    d->submitted = d->played = 0;
    d->busy_since = 0;
    d->filled = d->retried = false;
    if (R_FAILED(audrvUpdate(&d->driver))) return false;
    audrvVoiceStart(&d->driver, 0);
    return true;
}

static int device_queued(Device *d) {
    if (R_FAILED(audrvUpdate(&d->driver))) return -1;
    // Both counters wrap at 32 bits. A valid difference fits the pool.
    u32 queued = d->submitted - audrvVoiceGetPlayedSampleCount(&d->driver, 0);
    return queued <= BUFFERS * FRAMES ? (int)queued : -1;
}

static int free_wave(const Device *d) {
    for (int i = 0; i < BUFFERS; ++i) {
        const AudioDriverWaveBuf *wave = &d->waves[i];
        if (wave->state == AudioDriverWaveBufState_Free ||
            wave->state == AudioDriverWaveBufState_Done) return i;
    }
    return -1;
}

static int device_write(Device *d, const s16 *pcm) {
    if (R_FAILED(audrvUpdate(&d->driver))) return -1;
    // Accepting buffers after a reset does not prove that playback resumed.
    // Only actual sample progress (including counter wrap) rearms recovery.
    u32 played = audrvVoiceGetPlayedSampleCount(&d->driver, 0);
    if (played != d->played) {
        d->played = played;
        d->busy_since = 0;
        d->retried = false;
    }
    if (audrvVoiceIsPaused(&d->driver, 0)) {
        d->busy_since = 0;
        return 2;
    }
    int i = free_wave(d);
    bool recover = i < 0;
    if (recover) {
        // Five waves hold 62.5 ms. Keep ordinary short waits and drops,
        // but restart once after half a second of continuous backpressure.
        // Gaps longer than two maximum Opus packets can include suspension.
        u64 now = armGetSystemTick();
        if (!d->busy_since || armTicksToNs(now - d->last_busy) > 250000000ULL)
            d->busy_since = now;
        d->last_busy = now;
        if (armTicksToNs(now - d->busy_since) < 500000000ULL) return 2;
        if (d->retried || !device_clear(d)) return -1;
        d->retried = true;
        i = free_wave(d);
        if (i < 0) return -1;
    }
    d->busy_since = 0;
    u8 *dst = d->pool + i * BLOCK;
    memcpy(dst, pcm, BLOCK);
    armDCacheFlush(dst, BLOCK);
    // libnx considers a started voice playing as soon as it has a buffer.
    // Check for an underrun before attaching the next wave.
    bool restart = d->filled && !audrvVoiceIsPlaying(&d->driver, 0);
    if (!audrvVoiceAddWaveBuf(&d->driver, 0, &d->waves[i])) return -1;
    d->submitted += FRAMES;
    if (restart) audrvVoiceStart(&d->driver, 0);
    if (R_FAILED(audrvUpdate(&d->driver))) return -1;
    d->filled = true;
    return restart || recover ? 1 : 0;
}

// One synchronous command slot. Rust serializes requests with &mut self.
// No caller-owned pointers cross the thread boundary and no PCM can build up
// behind the five device buffers. The reply carries the actual driver result.
typedef enum { IDLE, OPEN, QUEUED, WRITE, WAIT, CLEAR, CLOSE } Command;
typedef struct {
    Thread thread;
    Mutex mutex;
    CondVar changed;
    Command command;
    bool cancelled;
    int result;
    s16 pcm[FRAMES * CHANNELS];
} Worker;

static void audio_thread(void *arg) {
    Worker *w = arg;
    Device *device = NULL;
    mutexLock(&w->mutex);
    for (;;) {
        while (w->command == IDLE) condvarWait(&w->changed, &w->mutex);
        Command command = w->command;
        // The slot stays busy until completion. Only the worker touches the
        // copied PCM while the driver runs, even after the caller times out.
        mutexUnlock(&w->mutex);
        int result = -1;
        switch (command) {
        case OPEN:
            device = device_open();
            result = device != NULL;
            break;
        case QUEUED: result = device_queued(device); break;
        case WRITE: result = device_write(device, w->pcm); break;
        case CLEAR: result = device_clear(device); break;
        case WAIT: {
            Result rc = eventWait(audrenGetFrameEvent(), 5000000ULL);
            result = R_SUCCEEDED(rc) || R_VALUE(rc) == KERNELRESULT(TimedOut);
            break;
        }
        case CLOSE:
            result = 0;
            if (device) device_close(device);
            device = NULL;
            break;
        default: break;
        }
        mutexLock(&w->mutex);
        if (w->cancelled && device) {
            w->command = CLOSE;
            continue;
        }
        w->result = result;
        w->command = IDLE;
        condvarWakeOne(&w->changed);
        if (!device) break;
    }
    mutexUnlock(&w->mutex);
}

// Called with the slot locked. libnx reacquires the mutex on timeout.
static bool wait_idle(Worker *w) {
    u64 start = armGetSystemTick();
    while (w->command != IDLE) {
        u64 elapsed = armTicksToNs(armGetSystemTick() - start);
        if (elapsed >= REQUEST_BUDGET_NS) return false;
        Result rc = condvarWaitTimeout(&w->changed, &w->mutex, REQUEST_BUDGET_NS - elapsed);
        if (R_FAILED(rc)) return w->command == IDLE;
    }
    return true;
}

static int request(Worker *w, Command command, const s16 *pcm) {
    mutexLock(&w->mutex);
    if (w->cancelled) {
        mutexUnlock(&w->mutex);
        return -1;
    }
    if (command != OPEN) {
        if (pcm) memcpy(w->pcm, pcm, BLOCK);
        w->command = command;
        condvarWakeOne(&w->changed);
    }
    if (!wait_idle(w)) {
        // Replace an unstarted request or close immediately after an
        // in-flight call. Never reuse this worker for another request.
        w->cancelled = true;
        w->command = CLOSE;
    }
    int result = w->cancelled ? -1 : w->result;
    mutexUnlock(&w->mutex);
    return result;
}

static void join_worker(Worker *w) {
    // Never release storage while the owner could still reference it.
    if (R_FAILED(threadWaitForExit(&w->thread))) return;
    threadClose(&w->thread);
    free(w);
}

// A worker whose CLOSE outlived the budget. The driver still owns its DMA
// pool and the process-wide renderer until the stall clears. Never join or
// free it here. Only the closing thread writes this slot, and the next open
// happens after that close returned, so no extra lock is required.
static Worker *parked;

static bool drain_parked(void) {
    Worker *w = parked;
    if (!w) return true;
    mutexLock(&w->mutex);
    bool done = wait_idle(w);
    mutexUnlock(&w->mutex);
    if (!done) return false;
    // Only non-blocking cleanup remains between IDLE and thread exit.
    if (R_FAILED(threadWaitForExit(&w->thread))) return false;
    parked = NULL;
    threadClose(&w->thread);
    free(w);
    return true;
}

Worker *ar_audio_open(size_t frames, size_t buffers) {
    if (frames != FRAMES || buffers != BUFFERS) return NULL;
    // Finish any parked teardown first. Audren is process-wide: a new device
    // must not initialize while the previous driver call is still unwinding.
    if (!drain_parked()) return NULL;
    Worker *w = calloc(1, sizeof(*w));
    if (!w) return NULL;
    mutexInit(&w->mutex);
    condvarInit(&w->changed);
    w->command = OPEN;
    if (R_FAILED(threadCreate(&w->thread, audio_thread, w, NULL, 0x10000, 0x2b, -2))) {
        free(w);
        return NULL;
    }
    if (R_FAILED(threadStart(&w->thread))) {
        threadClose(&w->thread);
        free(w);
        return NULL;
    }
    int opened = request(w, OPEN, NULL);
    if (opened < 0) {
        parked = w;
        return NULL;
    }
    if (!opened) {
        join_worker(w);
        return NULL;
    }
    return w;
}

int ar_audio_queued(Worker *w) { return request(w, QUEUED, NULL); }
int ar_audio_write(Worker *w, const s16 *pcm) { return request(w, WRITE, pcm); }
bool ar_audio_clear(Worker *w) { return request(w, CLEAR, NULL) == 1; }
bool ar_audio_wait(Worker *w) { return request(w, WAIT, NULL) == 1; }
void ar_audio_close(Worker *w) {
    // A previous timeout already requested teardown. Do not spend a
    // second budget waiting for the same driver call.
    if (request(w, CLOSE, NULL) < 0) {
        parked = w;
        return;
    }
    join_worker(w);
}
