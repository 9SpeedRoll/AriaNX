// Keep libnx bitfields, inline driver operations and DMA allocation in C.
// Rust owns packet handling, mixing, buffering and the retry budget.
#include <switch.h>
#include <malloc.h>
#include <stdlib.h>
#include <string.h>

enum { FRAMES = 600, BUFFERS = 5, CHANNELS = 2, BLOCK = FRAMES * CHANNELS * sizeof(s16) };
typedef struct {
    AudioDriver driver;
    AudioDriverWaveBuf waves[BUFFERS];
    u8 *pool;
    u32 submitted;
    bool initialized, created, started, voice;
} Device;

void ar_audio_close(Device *d) {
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

Device *ar_audio_open(size_t frames, size_t buffers) {
    static const AudioRendererConfig config = {
        .output_rate = AudioRendererOutputRate_48kHz,
        .num_voices = 24, .num_sinks = 1, .num_mix_objs = 1, .num_mix_buffers = 2,
    };
    static const u8 channels[CHANNELS] = {0, 1};
    if (frames != FRAMES || buffers != BUFFERS) return NULL;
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
    ar_audio_close(d);
    return NULL;
}

bool ar_audio_clear(Device *d) {
    audrvVoiceStop(&d->driver, 0);
    d->submitted = 0;
    if (R_FAILED(audrvUpdate(&d->driver))) return false;
    audrvVoiceStart(&d->driver, 0);
    return true;
}

int ar_audio_queued(Device *d) {
    if (R_FAILED(audrvUpdate(&d->driver))) return -1;
    // Both counters wrap at 32 bits. A valid difference fits the pool.
    u32 queued = d->submitted - audrvVoiceGetPlayedSampleCount(&d->driver, 0);
    return queued <= BUFFERS * FRAMES ? (int)queued : -1;
}

void ar_audio_wait(void) {
    // A stalled renderer must not block teardown indefinitely.
    eventWait(audrenGetFrameEvent(), 5000000ULL);
}

int ar_audio_write(Device *d, const s16 *pcm) {
    if (R_FAILED(audrvUpdate(&d->driver))) return -1;
    for (int i = 0; i < BUFFERS; ++i) {
        AudioDriverWaveBuf *wave = &d->waves[i];
        if (wave->state != AudioDriverWaveBufState_Free &&
            wave->state != AudioDriverWaveBufState_Done) continue;
        u8 *dst = d->pool + i * BLOCK;
        memcpy(dst, pcm, BLOCK);
        armDCacheFlush(dst, BLOCK);
        if (!audrvVoiceAddWaveBuf(&d->driver, 0, wave)) return -1;
        d->submitted += FRAMES;
        bool restart = !audrvVoiceIsPlaying(&d->driver, 0);
        if (restart) audrvVoiceStart(&d->driver, 0);
        if (R_FAILED(audrvUpdate(&d->driver))) return -1;
        return restart ? 1 : 0;
    }
    return 2;
}
