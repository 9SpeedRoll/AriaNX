#include <switch.h>
#include <stdatomic.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <deko3d.h>
#include <libavutil/buffer.h>
#include <libavutil/frame.h>
#include <libavutil/hwcontext.h>
#include <libavutil/hwcontext_nvtegra.h>
#include <libavutil/pixfmt.h>

#define LOG_PATH "sdmc:/switch/AriaNX-Rust-Stress/stress.log"
#define CANARY 0xA5A5A5A5A5A5A5A5ULL
#define CANARY_BYTES 64

static FILE *log_file;
static atomic_bool stop;

static void log_line(const char *fmt, ...) {
    char text[512];
    va_list args;
    va_start(args, fmt);
    vsnprintf(text, sizeof(text), fmt, args);
    va_end(args);
    uint64_t ns = armTicksToNs(armGetSystemTick());
    fprintf(stdout, "[%16llu] %s\n", (unsigned long long)ns, text);
    fflush(stdout);
    if (log_file) {
        fprintf(log_file, "[%16llu] %s\n", (unsigned long long)ns, text);
        fflush(log_file);
    }
}

static void write_canary(void *block, size_t size) {
    uint64_t *tail = (uint64_t *)((uint8_t *)block + size);
    for (size_t i = 0; i < CANARY_BYTES / sizeof(uint64_t); ++i) tail[i] = CANARY;
}

static bool check_canary(const void *block, size_t size) {
    const uint64_t *tail = (const uint64_t *)((const uint8_t *)block + size);
    for (size_t i = 0; i < CANARY_BYTES / sizeof(uint64_t); ++i)
        if (tail[i] != CANARY) return false;
    return true;
}

static void *alloc_checked(size_t size) {
    void *block = calloc(1, size + CANARY_BYTES);
    if (!block) return NULL;
    write_canary(block, size);
    memset(block, 0x5A, size);
    return block;
}

static void free_checked(void *block, size_t size, const char *what) {
    if (!block) return;
    if (!check_canary(block, size)) {
        log_line("CANARY FAIL %s size=0x%zx ptr=%p", what, size, block);
        abort();
    }
    free(block);
}

static uint64_t next_random(uint64_t *state) {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    return *state;
}

static void alloc_worker(void *arg) {
    uint64_t state = (uint64_t)(uintptr_t)arg * 0x9E3779B97F4A7C15ULL ^ armGetSystemTick();
    static const size_t sizes[] = {
        0x20, 0x60, 0x110, 0x410, 0x1010, 0x4040, 0x10040,
        0x3f000, 0x40000, 0x405a0, 0x41070, 0x42000, 0x80000
    };
    void *live[16] = {0};
    size_t live_size[16] = {0};
    unsigned live_count = 0;
    for (unsigned iteration = 0; !atomic_load(&stop) && iteration < 200000; ++iteration) {
        size_t size = sizes[next_random(&state) % (sizeof(sizes) / sizeof(sizes[0]))];
        void *block = alloc_checked(size);
        if (!block) break;
        if (live_count < 16) {
            live[live_count] = block;
            live_size[live_count] = size;
            live_count++;
        } else {
            unsigned index = next_random(&state) % 16;
            free_checked(live[index], live_size[index], "worker-replace");
            live[index] = block;
            live_size[index] = size;
        }
        if ((iteration & 4095) == 0) log_line("worker %llu iteration=%u", (unsigned long long)(uintptr_t)arg, iteration);
    }
    for (unsigned i = 0; i < live_count; ++i) free_checked(live[i], live_size[i], "worker-final");
}

static void run_alloc_stress(unsigned threads) {
    log_line("alloc stress threads=%u", threads);
    Thread workers[8];
    if (threads > 8) threads = 8;
    unsigned created = 0;
    for (unsigned i = 0; i < threads; ++i) {
        if (R_FAILED(threadCreate(&workers[i], alloc_worker, (void *)(uintptr_t)(i + 1),
                                  NULL, 0x80000, 0x30, -2))) {
            log_line("threadCreate failed %u", i);
            break;
        }
        created++;
        threadStart(&workers[i]);
    }
    threads = created;
    for (unsigned i = 0; i < threads; ++i) {
        threadWaitForExit(&workers[i]);
        threadClose(&workers[i]);
    }
    log_line("alloc stress done");
}

static void deko3d_debug(void *userData, const char *context, DkResult result, const char *message) {
    (void)userData;
    log_line("deko3d error ctx=%s result=%d msg=%s", context ? context : "?", (int)result, message ? message : "?");
}

static void run_deko3d_stress(unsigned iterations) {
    log_line("deko3d stress iterations=%u", iterations);
    for (unsigned iteration = 0; iteration < iterations && !atomic_load(&stop); ++iteration) {
        DkDeviceMaker dm;
        dkDeviceMakerDefaults(&dm);
        dm.cbDebug = deko3d_debug;
        log_line("deko3d device create iteration=%u", iteration);
        DkDevice device = dkDeviceCreate(&dm);
        if (!device) {
            log_line("deko3d device create failed iteration=%u", iteration);
            break;
        }
        DkQueueMaker qm;
        dkQueueMakerDefaults(&qm, device);
        log_line("deko3d queue create iteration=%u", iteration);
        DkQueue queue = dkQueueCreate(&qm);
        if (!queue) {
            log_line("deko3d queue create failed iteration=%u", iteration);
            dkDeviceDestroy(device);
            break;
        }
        for (unsigned i = 0; i < 32; ++i) {
            size_t size = (0x1000 + (i * 0x8000)) & ~0xFFFu;
            void *storage = aligned_alloc(4096, size + 4096);
            if (!storage) {
                log_line("deko3d storage alloc failed iteration=%u i=%u size=0x%zx", iteration, i, size);
                break;
            }
            write_canary(storage, size);
            DkMemBlockMaker mk;
            dkMemBlockMakerDefaults(&mk, device, size);
            mk.flags = (i & 1)
                ? (DkMemBlockFlags_Image | DkMemBlockFlags_CpuCached | DkMemBlockFlags_GpuCached)
                : (DkMemBlockFlags_CpuUncached | DkMemBlockFlags_GpuCached);
            mk.storage = storage;
            log_line("deko3d memblock begin iteration=%u i=%u size=0x%zx storage=%p", iteration, i, size, storage);
            DkMemBlock block = dkMemBlockCreate(&mk);
            log_line("deko3d memblock end iteration=%u i=%u block=%p", iteration, i, block);
            if (block) {
                volatile uint8_t *cpu = dkMemBlockGetCpuAddr(block);
                cpu[0] = (uint8_t)iteration;
                cpu[size - 1] = (uint8_t)i;
                dkMemBlockDestroy(block);
            }
            if (storage) {
                if (!check_canary(storage, size)) {
                    log_line("DEKO3D CANARY FAIL iteration=%u i=%u size=0x%zx", iteration, i, size);
                    abort();
                }
                free(storage);
            }
        }
        dkQueueDestroy(queue);
        dkDeviceDestroy(device);
        log_line("deko3d iteration=%u done", iteration);
    }
    log_line("deko3d stress done");
}

static void run_ffmpeg_stress(unsigned iterations) {
    log_line("ffmpeg stress iterations=%u", iterations);
    AVBufferRef *device = NULL;
    int err = av_hwdevice_ctx_create(&device, AV_HWDEVICE_TYPE_NVTEGRA, NULL, NULL, 0);
    if (err < 0 || !device) {
        log_line("nvtegra device create failed err=%d", err);
        return;
    }
    for (unsigned iteration = 0; iteration < iterations && !atomic_load(&stop); ++iteration) {
        AVBufferRef *frames_ref = av_hwframe_ctx_alloc(device);
        if (!frames_ref) break;
        AVHWFramesContext *frames = (AVHWFramesContext *)frames_ref->data;
        frames->format = AV_PIX_FMT_NVTEGRA;
        frames->sw_format = AV_PIX_FMT_NV12;
        frames->width = 1920;
        frames->height = 1080;
        frames->initial_pool_size = 4;
        err = av_hwframe_ctx_init(frames_ref);
        if (err < 0) {
            log_line("hwframe ctx init failed iteration=%u err=%d", iteration, err);
            av_buffer_unref(&frames_ref);
            break;
        }
        for (unsigned i = 0; i < 8; ++i) {
            AVFrame *frame = av_frame_alloc();
            if (!frame) break;
            frame->format = AV_PIX_FMT_NVTEGRA;
            frame->hw_frames_ctx = av_buffer_ref(frames_ref);
            err = av_hwframe_get_buffer(frames_ref, frame, 0);
            if (err < 0) log_line("hwframe get failed iteration=%u i=%u err=%d", iteration, i, err);
            av_frame_free(&frame);
        }
        av_buffer_unref(&frames_ref);
        log_line("ffmpeg iteration=%u done", iteration);
    }
    av_buffer_unref(&device);
    log_line("ffmpeg stress done");
}

static void run_client_path_stress(unsigned iterations) {
    log_line("client-path stress iterations=%u", iterations);
    DkDeviceMaker dm;
    dkDeviceMakerDefaults(&dm);
    DkDevice device = dkDeviceCreate(&dm);
    if (!device) {
        log_line("client-path device create failed");
        return;
    }
    DkQueueMaker qm;
    dkQueueMakerDefaults(&qm, device);
    DkQueue queue = dkQueueCreate(&qm);
    if (!queue) {
        log_line("client-path queue create failed");
        dkDeviceDestroy(device);
        return;
    }
    AVBufferRef *hw_device = NULL;
    int err = av_hwdevice_ctx_create(&hw_device, AV_HWDEVICE_TYPE_NVTEGRA, NULL, NULL, 0);
    if (err < 0 || !hw_device) {
        log_line("client-path nvtegra device create failed err=%d", err);
        dkQueueDestroy(queue);
        dkDeviceDestroy(device);
        return;
    }
    for (unsigned iteration = 0; iteration < iterations && !atomic_load(&stop); ++iteration) {
        AVBufferRef *frames_ref = av_hwframe_ctx_alloc(hw_device);
        if (!frames_ref) break;
        AVHWFramesContext *frames = (AVHWFramesContext *)frames_ref->data;
        frames->format = AV_PIX_FMT_NVTEGRA;
        frames->sw_format = AV_PIX_FMT_NV12;
        frames->width = 1920;
        frames->height = 1080;
        frames->initial_pool_size = 4;
        err = av_hwframe_ctx_init(frames_ref);
        if (err < 0) {
            log_line("client-path hwframe ctx init failed iteration=%u err=%d", iteration, err);
            av_buffer_unref(&frames_ref);
            break;
        }
        for (unsigned i = 0; i < 8; ++i) {
            AVFrame *frame = av_frame_alloc();
            if (!frame) break;
            frame->format = AV_PIX_FMT_NVTEGRA;
            frame->hw_frames_ctx = av_buffer_ref(frames_ref);
            err = av_hwframe_get_buffer(frames_ref, frame, 0);
            if (err < 0) {
                log_line("client-path hwframe get failed iteration=%u i=%u err=%d", iteration, i, err);
                av_frame_free(&frame);
                continue;
            }
            if (frame->buf[0] && frame->buf[0]->size >= sizeof(AVNVTegraFrame)) {
                const AVNVTegraFrame *hw = (const AVNVTegraFrame *)frame->buf[0]->data;
                if (hw->map_ref && hw->map_ref->data && hw->map_ref->size >= sizeof(AVNVTegraMap)) {
                    AVNVTegraMap *map = (AVNVTegraMap *)hw->map_ref->data;
                    uint32_t size = av_nvtegra_map_get_size(map);
                    void *storage = av_nvtegra_map_get_addr(map);
                    AVBufferRef *map_ref = av_buffer_ref(hw->map_ref);
                    if (map_ref && size && storage) {
                        DkMemBlockMaker mk;
                        dkMemBlockMakerDefaults(&mk, device, size);
                        mk.flags = DkMemBlockFlags_Image | DkMemBlockFlags_CpuCached | DkMemBlockFlags_GpuCached;
                        mk.storage = storage;
                        DkMemBlock block = dkMemBlockCreate(&mk);
                        if (block) dkMemBlockDestroy(block);
                    }
                    av_buffer_unref(&map_ref);
                }
            }
            av_frame_free(&frame);
        }
        av_buffer_unref(&frames_ref);
        log_line("client-path iteration=%u done", iteration);
    }
    av_buffer_unref(&hw_device);
    dkQueueDestroy(queue);
    dkDeviceDestroy(device);
    log_line("client-path stress done");
}

int main(int argc, char **argv) {
    (void)argc;
    (void)argv;
    consoleInit(NULL);
    fsdevMountSdmc();
    log_file = fopen(LOG_PATH, "w");
    if (!log_file) log_file = fopen(LOG_PATH, "a");
    log_line("AriaNX-Rust-Stress start");
    log_line("phase: deko3d-only");
    run_deko3d_stress(1);
    log_line("phase: alloc");
    run_alloc_stress(4);
    log_line("phase: deko3d-after-alloc");
    run_deko3d_stress(8);
    log_line("phase: ffmpeg");
    run_ffmpeg_stress(8);
    log_line("phase: client-path");
    run_client_path_stress(8);
    log_line("AriaNX-Rust-Stress done");
    if (log_file) fclose(log_file);
    consoleExit(NULL);
    appletExit();
    return 0;
}