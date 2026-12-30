// deko3d owns opaque image layouts, command descriptors and queue synchronization.
// Geometry, color transforms, embedded shaders and session ownership live in Rust.
#include <switch.h>
#include <deko3d.h>
#include <libavutil/hwcontext_nvtegra.h>
#include <stdlib.h>
#include <string.h>
#include "storage.h"

#include <stdarg.h>
#include <stdatomic.h>

// Only called for a requested sweep offset on a new renderer. Discard any
// latched signal. A zero tick means the delay was unanchored. Never wait
// indefinitely or refuse to draw if the display service cannot supply vsync.
uint64_t ar_video_phase_once(uint32_t offset_us) {
    if (offset_us >= 16667) return 0;
    ViDisplay display = {0};
    Event ev = {0};
    uint64_t anchor = 0;
    if (R_SUCCEEDED(viOpenDefaultDisplay(&display))) {
        if (R_SUCCEEDED(viGetDisplayVsyncEvent(&display, &ev))) {
            eventClear(&ev);
            if (R_SUCCEEDED(eventWait(&ev, 25000000ULL))) anchor = armGetSystemTick();
            eventClose(&ev);
        }
        viCloseDisplay(&display);
    }
    const uint64_t elapsed = anchor ? armTicksToNs(armGetSystemTick() - anchor) : 0;
    const uint64_t target = (uint64_t)offset_us * 1000;
    if (target > elapsed) svcSleepThread(target - elapsed);
    return anchor;
}

// One presentation owner. The watchdog never queries a deko3d object.
static _Atomic unsigned gpu_wait;
unsigned ar_video_wait_stage(void) {
    return atomic_load_explicit(&gpu_wait, memory_order_relaxed);
}
#include <stdbool.h>
#include <stdio.h>
#include "ownership.h"
#include "gpu_trace.h"
#include "dashboard.h"

void art_buffer_unref(AVBufferRef **ref);
void art_retire_buffer(AVBufferRef **ref);

// Crash diagnosis only. Ordinary builds contain none of it, because it writes
// to the SD card several times per picture on the drawing thread.
#ifndef ARTEMIS_RENDER_TRACE
#define ARTEMIS_RENDER_TRACE 0
#endif
#if ARTEMIS_RENDER_TRACE
#define TRACE_PATH "sdmc:/Artemis-render-trace.log"
// The display owner publishes a process-lifetime sink. Worker diagnostics
// can run during startup, including a retry after a failed file open.
static _Atomic bool trace_enabled;
static _Atomic(FILE *) trace_file;
static Mutex trace_mutex;

static void trace_init(void) {
    if (!atomic_load_explicit(&trace_file, memory_order_relaxed))
        atomic_store_explicit(&trace_file, fopen(TRACE_PATH, "w"), memory_order_release);
}

static void trace_line_impl(const char *fmt, ...) {
    FILE *file = atomic_load_explicit(&trace_file, memory_order_acquire);
    if (!file) return;
    char text[256];
    va_list args;
    va_start(args, fmt);
    vsnprintf(text, sizeof(text), fmt, args);
    va_end(args);
    uint64_t ns = armTicksToNs(armGetSystemTick());
    mutexLock(&trace_mutex);
    fprintf(file, "[%16llu] %s\n", (unsigned long long)ns, text);
    fflush(file);
    mutexUnlock(&trace_mutex);
}

#define trace_line(...) \
    do { if (atomic_load_explicit(&trace_enabled, memory_order_relaxed)) trace_line_impl(__VA_ARGS__); } while (0)

void ar_video_set_trace(bool enabled) {
    if (enabled) trace_init();
    atomic_store_explicit(&trace_enabled, enabled, memory_order_relaxed);
    trace_line(enabled ? "trace enabled" : "trace disabled");
}

void art_diag(const char *msg, size_t len) {
    if (!atomic_load_explicit(&trace_enabled, memory_order_relaxed) || !msg) return;
    trace_line_impl("diag %.*s", (int)(len > 255 ? 255 : len), msg);
}
#else
#define trace_line(...) ((void)0)
void ar_video_set_trace(bool enabled) { (void)enabled; }
void art_diag(const char *msg, size_t len) { (void)msg; (void)len; }
#endif

typedef struct {
    float uniform[6][4];
    float viewport[4];
    uint32_t scissor[4];
} Draw;
_Static_assert(sizeof(Draw) == 128 && offsetof(Draw, viewport) == 96, "Rust draw ABI");

enum { DECODE = 1, RCAS = 5, PRESENT = 6, SHADER_COUNT = 7, POST_COUNT = 3 };
// The presentation shader optionally performs dithering. Tag it separately
// for statistics without treating the tag as a shader index.
enum { DITHER = 7, MAX_PASSES = POST_COUNT + 1, REPORTS = MAX_PASSES + 1 };
typedef struct {
    uint64_t payload, timestamp;
} Counter;
typedef struct {
    uint64_t submit_ns;
    uint32_t direct, stages[MAX_PASSES];
    uint32_t count;
    uint64_t duration_ns[MAX_PASSES];
    uint64_t fence_ns, acquire_ns, present_ns;
} Timings;
_Static_assert(sizeof(Counter) == 16, "deko3d counter layout");
_Static_assert(sizeof(Timings) == 88 && offsetof(Timings, duration_ns) == 32 &&
               offsetof(Timings, fence_ns) == 64, "Rust timings ABI");
typedef struct {
    const uint8_t *data;
    uint32_t len;
} Shader;
typedef struct {
    uint32_t shader, width, height, bytes;
    uint32_t constants[6][4];
} Pass;
typedef struct {
    Draw direct;
    Pass passes[POST_COUNT + 1];
} FramePlan;
_Static_assert(sizeof(Shader) == 16 && offsetof(Shader, len) == 8, "Rust shader ABI");
_Static_assert(sizeof(Pass) == 112 && offsetof(Pass, constants) == 16, "Rust pass ABI");
_Static_assert(sizeof(FramePlan) == 576 && offsetof(FramePlan, passes) == 128, "Rust frame ABI");

typedef struct {
    DkImage image;
    DkImageView view;
    VideoBlock memory;
    DkImageRect rect;
    uint64_t dashboard[DASH_PANELS];
} Surface;

// One entry per decoder surface in rotation: up to 16 references plus queued
// and displayed pictures. Fewer would recreate a memory block on every frame.
enum { SLOTS = 2, CACHE_SIZE = 40 };
typedef struct {
    DkMemBlock block;
    AVBufferRef *map_ref;
    uint32_t offset;
    DkImageDescriptor images[2];
} Import;

typedef struct {
    DkCmdBuf cmd;
    VideoBlock commands, bindings;
    AVBufferRef *held;
    Import *source;
    Surface *layer;
    Surface post[POST_COUNT];
    // Held through this slot's submission fence, including the final copy.
    Surface completed;
    DkFence fence;
    bool pending;
    uint32_t reports_offset, stages[MAX_PASSES], count;
    GpuRow trace;
    FENCE_OWNER_FIELD
} Submission;

// Owned by the UI thread. The native side re-evaluates it after any blocking
// fence wait and immediately before submission, so a disconnect or a
// generation reset during the wait can never present an obsolete picture.
typedef bool (*StaleProbe)(const void *context);

typedef struct {
    DkDevice device;
    DkQueue queue;
    DkSwapchain swapchain;
    Surface target[3], plane[2], layers[SLOTS], *overlay;
    DkImageRect destination;
    Dashboard dashboard;
    VideoBlock code, upload;
    DkShader shaders[SHADER_COUNT];
    Submission slots[SLOTS], *work;
    bool in_place, seeded;
    bool copy_unavailable;
    uint64_t in_place_writes;
    bool overlap_unavailable;
    bool deferred_wait;
    DkFence image_fence;
    unsigned last;
    int acquired, shown; // image index, -1 before the first
    unsigned images; // 2, or 3 with swap interval 0
    Import cache[CACHE_SIZE];
    unsigned evict;
    AVBufferRef *pool;
    uint32_t y_size, uv_offset, uv_size;
    uint64_t last_sample;
    Timings timings;
    GpuTrace trace;
} Video;

enum { VERTICES = 0, IMAGES = 256, SAMPLERS = 512, UNIFORMS = 768 };
enum { HW_IMAGE = 2, POST_IMAGE = 4 };
_Static_assert(IMAGES + (POST_IMAGE + POST_COUNT) * sizeof(DkImageDescriptor) <= SAMPLERS, "descriptor layout");
static const float vertices[4][5] = {
    {-1,  1, 0, 0, 0}, {-1, -1, 0, 0, 1},
    { 1, -1, 0, 1, 1}, { 1,  1, 0, 1, 0},
};

static uint32_t overlay_pitch(uint32_t width) {
    // Pitch-linear RGBA8 rows must begin on a 2D engine stride boundary.
    return (width * 4 + DK_IMAGE_LINEAR_STRIDE_ALIGNMENT - 1) & ~(DK_IMAGE_LINEAR_STRIDE_ALIGNMENT - 1);
}

static bool surface(Video *v, Surface *s, uint32_t w, uint32_t h, DkImageFormat format,
                    uint32_t flags) {
    DkImageLayoutMaker maker;
    dkImageLayoutMakerDefaults(&maker, v->device);
    maker.format = format;
    maker.flags = flags;
    if (flags & DkImageFlags_PitchLinear) maker.pitchStride = overlay_pitch(w);
    maker.dimensions[0] = w;
    maker.dimensions[1] = h;
    maker.dimensions[2] = 1;
    DkImageLayout layout;
    dkImageLayoutInitialize(&layout, &maker);
    uint32_t bytes = dkImageLayoutGetSize(&layout);
    uint32_t access = (flags & DkImageFlags_PitchLinear)
        ? DkMemBlockFlags_CpuUncached | DkMemBlockFlags_GpuUncached
        : DkMemBlockFlags_Image | DkMemBlockFlags_GpuCached;
    if (!video_block_create(&s->memory, v->device, bytes, access)) return false;
    dkImageInitialize(&s->image, &layout, s->memory.handle, 0);
    dkImageViewDefaults(&s->view, &s->image);
    s->rect = (DkImageRect){0, 0, 0, w, h, 1};
    return true;
}

typedef struct {
    uintptr_t base, y, uv;
    uint32_t size;
    int32_t pitch[2];
} Mapping;
_Static_assert(sizeof(Mapping) == 40 && offsetof(Mapping, pitch) == 28, "Rust mapping ABI");

bool ar_video_mapping(const AVFrame *frame, Mapping *out) {
    if (!frame || frame->format != AV_PIX_FMT_NVTEGRA || !frame->buf[0] ||
        frame->buf[1] || !frame->buf[0]->data || frame->buf[0]->size < sizeof(AVNVTegraFrame) ||
        !frame->data[0] || !frame->data[1] || frame->data[2]) return false;
    if (!frame->hw_frames_ctx || frame->hw_frames_ctx->size < sizeof(AVHWFramesContext)) return false;
    const AVHWFramesContext *ctx = (const AVHWFramesContext *)frame->hw_frames_ctx->data;
    if (!ctx || ctx->sw_format != AV_PIX_FMT_NV12) return false;
    const AVNVTegraFrame *hw = (const AVNVTegraFrame *)frame->buf[0]->data;
    if (!hw->map_ref || !hw->map_ref->data || hw->map_ref->size < sizeof(AVNVTegraMap))
        return false;
    AVNVTegraMap *map = av_nvtegra_frame_get_fbuf_map(frame);
    // libnx changes page attributes on creation/close of an uncached alias.
    // Never change the cache policy of storage still owned by FFmpeg.
    if (map->is_linear || !map->map.has_init || !map->map.is_cpu_cacheable) return false;
    *out = (Mapping){
        (uintptr_t)av_nvtegra_map_get_addr(map), (uintptr_t)frame->data[0],
        (uintptr_t)frame->data[1], av_nvtegra_map_get_size(map),
        {frame->linesize[0], frame->linesize[1]}
    };
    return true;
}

// Keep the underlying allocation alive independently of the decoded picture.
// Only retire unused entries. Destroy the alias before releasing its storage.
static void release_import(Import *entry) {
    trace_line("release_import begin entry=%p block=%p map_ref=%p", entry, entry->block, entry->map_ref);
    if (entry->block) dkMemBlockDestroy(entry->block);
    trace_line("release_import block destroyed entry=%p", entry);
    art_buffer_unref(&entry->map_ref);
    trace_line("release_import map_ref unreffed entry=%p", entry);
    *entry = (Import){0};
}

static void clear_cache(Video *v) {
    REQUIRE_OWNER(!v->slots[0].source && !v->slots[1].source, 7, v);
    trace_line("clear_cache begin v=%p pool=%p", v, v->pool);
    for (unsigned i = 0; i < CACHE_SIZE; ++i) release_import(&v->cache[i]);
    trace_line("clear_cache imports released v=%p pool=%p", v, v->pool);
    art_buffer_unref(&v->pool);
    trace_line("clear_cache pool unreffed v=%p", v);
    v->evict = 0;
}

static void release_surface(Surface *s);

static void destroy_slot(Submission *s) {
    trace_line("destroy_slot begin s=%p cmd=%p held=%p", s, s->cmd, s->held);
    if (s->cmd) dkCmdBufDestroy(s->cmd);
    for (unsigned i = 0; i < POST_COUNT; ++i) release_surface(&s->post[i]);
    release_surface(&s->completed);
    video_block_destroy(&s->commands);
    video_block_destroy(&s->bindings);
    trace_line("destroy_slot blocks destroyed s=%p", s);
    art_buffer_unref(&s->held);
    trace_line("destroy_slot held freed s=%p", s);
    *s = (Submission){0};
}

static void release_surface(Surface *s) {
    trace_line("release_surface begin s=%p handle=%p", s, s->memory.handle);
    video_block_destroy(&s->memory);
    trace_line("release_surface done s=%p", s);
    *s = (Surface){0};
}

// False transfers nothing. In particular, never destroy a healthy queue with
// an outstanding timed-out fence: deko3d's destructor calls waitIdle internally.
// Once the last draw completes, the SDK still controls its final channel drain.
bool ar_video_close(Video *v, int64_t timeout_ns) {
    if (!v) return true;
    VERIFY_OWNER(&v->slots[0]);
    VERIFY_OWNER(&v->slots[1]);
    REQUIRE_OWNER(v->last < SLOTS && (v->slots[v->last].pending ||
                  !v->slots[1 - v->last].pending), 8, v);
    trace_line("close begin v=%p timeout=%lld last=%u acquired=%d", v, (long long)timeout_ns, v->last, v->acquired);
    // Both slots use the same ordered queue. Its last fence covers both
    // submissions and preserves a single timeout budget on disconnect.
    Submission *last = &v->slots[v->last];
    if (last->pending && !dkQueueIsInErrorState(v->queue) &&
        dkFenceWait(&last->fence, timeout_ns) != DkResult_Success) {
        trace_line("close fence wait failed v=%p", v);
        return false;
    }
    // Closing an errored queue stops its channel before any backing memory
    // (including the shared FFmpeg mapping) is released.
    if (v->queue) dkQueueDestroy(v->queue);
    trace_line("close queue destroyed v=%p", v);
    // The window outlives this swapchain. Hand it back with the default pacing.
    if (v->swapchain && v->images > 2) dkSwapchainSetSwapInterval(v->swapchain, 1);
    if (v->swapchain) dkSwapchainDestroy(v->swapchain);
    // Disconnecting can leave slot 2 marked as preallocated, without its buffer.
    // A later two-image swapchain is then handed that slot when both of its own
    // are busy, and deko3d aborts. Unmark it for the menu and the next stream.
    if (v->swapchain && v->images > 2)
        bqSetPreallocatedBuffer(&nwindowGetDefault()->bq, 2, NULL);
    trace_line("close swapchain destroyed v=%p", v);
    for (unsigned i = 0; i < SLOTS; ++i) destroy_slot(&v->slots[i]);
    trace_line("close slots destroyed v=%p", v);
    clear_cache(v);
    for (int i = 0; i < 3; ++i) release_surface(&v->target[i]);
    for (int i = 0; i < 2; ++i) release_surface(&v->plane[i]);
    for (unsigned i = 0; i < SLOTS; ++i) release_surface(&v->layers[i]);
    trace_line("close surfaces released v=%p", v);
    video_block_destroy(&v->code);
    trace_line("close code destroyed v=%p", v);
    video_block_destroy(&v->upload);
    trace_line("close upload destroyed v=%p", v);
    if (v->device) dkDeviceDestroy(v->device);
    trace_line("close device destroyed v=%p", v);
    trace_line("close freeing v=%p", v);
    free(v);
    return true;
}

static bool create_slot(Video *v, Submission *s, uint32_t reports_offset) {
    const uint32_t shared = DkMemBlockFlags_CpuUncached | DkMemBlockFlags_GpuCached;
    const uint32_t bytes = UNIFORMS + (POST_COUNT + 1) * DK_UNIFORM_BUF_ALIGNMENT;
    DkCmdBufMaker cm;
    dkCmdBufMakerDefaults(&cm, v->device);
    if (!(s->cmd = dkCmdBufCreate(&cm)) ||
        !video_block_create(&s->commands, v->device, 65536, shared) ||
        !video_block_create(&s->bindings, v->device, bytes, shared)) {
        destroy_slot(s);
        return false;
    }
    dkCmdBufAddMemory(s->cmd, s->commands.handle, 0, dkMemBlockGetSize(s->commands.handle));
    s->reports_offset = reports_offset;
    uint8_t *binding = dkMemBlockGetCpuAddr(s->bindings.handle);
    memcpy(binding + VERTICES, vertices, sizeof(vertices));
    DkImageDescriptor *images = (DkImageDescriptor *)(binding + IMAGES);
    for (int i = 0; i < 2; ++i)
        dkImageDescriptorInitialize(&images[i], &v->plane[i].view, false, false);
    DkSampler sampler;
    dkSamplerDefaults(&sampler);
    sampler.minFilter = sampler.magFilter = DkFilter_Linear;
    for (int i = 0; i < 3; ++i) sampler.wrapMode[i] = DkWrapMode_ClampToEdge;
    dkSamplerDescriptorInitialize((DkSamplerDescriptor *)(binding + SAMPLERS), &sampler);
    return true;
}

Video *ar_video_open(uint32_t w, uint32_t h, uint32_t screen_w, uint32_t screen_h,
                     const Shader *shaders, uint32_t count, bool triple) {
    if (count != SHADER_COUNT) return NULL;
    uint32_t code_size = DK_SHADER_CODE_UNUSABLE_SIZE;
    for (unsigned i = 0; i < count; ++i) {
        if (!shaders[i].len || shaders[i].len % DK_SHADER_CODE_ALIGNMENT ||
            shaders[i].len > UINT32_MAX - DK_MEMBLOCK_ALIGNMENT - code_size) return NULL;
        code_size += shaders[i].len;
    }
    Video *v = calloc(1, sizeof(*v));
    if (!v) return NULL;
    trace_line("open begin v=%p w=%u h=%u screen=%ux%u count=%u", v, w, h, screen_w, screen_h, count);
    DkDeviceMaker dm;
    dkDeviceMakerDefaults(&dm);
    if (!(v->device = dkDeviceCreate(&dm))) goto fail;
    DkQueueMaker qm;
    dkQueueMakerDefaults(&qm, v->device);
    if (!(v->queue = dkQueueCreate(&qm))) goto fail;
    v->acquired = v->shown = -1;

    const uint32_t shared = DkMemBlockFlags_CpuUncached | DkMemBlockFlags_GpuCached;
    const uint32_t cw = (w + 1) / 2, ch = (h + 1) / 2;
    v->y_size = w * h;
    v->uv_offset = (v->y_size + 255) & ~255u;
    v->uv_size = 2 * cw * ch;
    const uint32_t reports = (v->uv_offset + v->uv_size + 15) & ~15u;
    if (!video_block_create(&v->code, v->device, code_size, shared | DkMemBlockFlags_Code) ||
        !video_block_create(&v->upload, v->device, reports + SLOTS * REPORTS * sizeof(Counter),
                            DkMemBlockFlags_CpuUncached | DkMemBlockFlags_GpuUncached)) goto fail;

    uint8_t *code = dkMemBlockGetCpuAddr(v->code.handle);
    uint32_t cursor = 0;
    DkShaderMaker sm;
    for (unsigned i = 0; i < count; ++i) {
        memcpy(code + cursor, shaders[i].data, shaders[i].len);
        dkShaderMakerDefaults(&sm, v->code.handle, cursor);
        dkShaderInitialize(&v->shaders[i], &sm);
        if (!dkShaderIsValid(&v->shaders[i]) ||
            dkShaderGetStage(&v->shaders[i]) != (i ? DkStage_Fragment : DkStage_Vertex)) goto fail;
        cursor += shaders[i].len;
    }

    const uint32_t flags = DkImageFlags_BlockLinear;
    if (!surface(v, &v->plane[0], w, h, DkImageFormat_R8_Unorm, flags) ||
        !surface(v, &v->plane[1], cw, ch, DkImageFormat_RG8_Unorm, flags)) goto fail;
    if (!create_slot(v, &v->slots[0], reports)) goto fail;
    v->work = &v->slots[0];

    v->images = triple ? 3 : 2;
    const DkImage *targets[3];
    for (unsigned i = 0; i < v->images; ++i) {
        if (!surface(v, &v->target[i], screen_w, screen_h, DkImageFormat_RGBA8_Unorm,
                     DkImageFlags_UsageRender | DkImageFlags_UsagePresent |
                     DkImageFlags_Usage2DEngine)) goto fail;
        targets[i] = &v->target[i].image;
    }
    DkSwapchainMaker swap;
    dkSwapchainMakerDefaults(&swap, v->device, nwindowGetDefault(), targets, v->images);
    if (!(v->swapchain = dkSwapchainCreate(&swap))) goto fail;
    // Interval 0 lets the compositor take the newest finished picture and
    // drop a queued older one. It needs the spare image to draw that picture.
    if (triple) dkSwapchainSetSwapInterval(v->swapchain, 0);
    trace_line("open done v=%p", v);
    return v;
fail:
    ar_video_close(v, 0);
    return NULL;
}

// Called only after retiring the preceding frame. Reuse matching targets, and
// release obsolete sizes before allocating replacements for e.g. rotation.
static bool prepare_post(Video *v, const FramePlan *frame, unsigned *skip) {
    REQUIRE_OWNER(!v->work->pending, 9, v->work);
    for (unsigned i = 0; i < POST_COUNT; ++i) {
        Surface *s = &v->work->post[i];
        const Pass *pass = &frame->passes[i];
        if (pass->width != s->rect.width || pass->height != s->rect.height)
            release_surface(s);
    }
    if (!frame->passes[0].shader) return false;

    uint8_t *base = dkMemBlockGetCpuAddr(v->work->bindings.handle);
    DkImageDescriptor *images = (DkImageDescriptor *)(base + IMAGES);
    for (unsigned i = 0; i < POST_COUNT; ++i) {
        const Pass *p = &frame->passes[i];
        if (!p->width) break;
        Surface *s = &v->work->post[i];
        if (!s->memory.handle && !surface(v, s, p->width, p->height, DkImageFormat_RGBA8_Unorm,
                     DkImageFlags_UsageRender)) {
            // RCAS is optional. Its successor is always the presentation pass,
            // which can sample the preceding RGB target directly.
            if (i && p->shader == RCAS && !frame->passes[i + 1].width) {
                release_surface(s);
                *skip = i;
                return true;
            }
            for (unsigned j = 0; j < POST_COUNT; ++j) release_surface(&v->work->post[j]);
            return false;
        }
        dkImageDescriptorInitialize(&images[POST_IMAGE + i], &s->view, false, false);
    }
    return true;
}

static void bind_target(DkCmdBuf cmd, Surface *target, const Draw *screen_rect) {
    dkCmdBufBindRenderTarget(cmd, &target->view, NULL);
    DkViewport screen = {0, 0, target->rect.width, target->rect.height, 0, 1};
    DkScissor full = {0, 0, target->rect.width, target->rect.height};
    dkCmdBufSetViewports(cmd, 0, &screen, 1);
    dkCmdBufSetScissors(cmd, 0, &full, 1);
    dkCmdBufClearColorFloat(cmd, 0, DkColorMask_RGBA, 0, 0, 0, 1);
    if (screen_rect) {
        const float *v = screen_rect->viewport;
        const uint32_t *s = screen_rect->scissor;
        DkViewport view = {v[0], v[1], v[2], v[3], 0, 1};
        DkScissor clip = {s[0], s[1], s[2], s[3]};
        dkCmdBufSetViewports(cmd, 0, &view, 1);
        dkCmdBufSetScissors(cmd, 0, &clip, 1);
    }
}

// The panels will overwrite their pixels. Only shade visible video in the
// gutters, dimming RGB by the same constant as a black 160/255 alpha layer.
// The target was cleared to black, including any letterboxing outside clip.
static void draw_gutters(DkCmdBuf cmd, const Dashboard *d, const uint32_t clip[4]) {
    DkColorState color;
    dkColorStateDefaults(&color);
    dkColorStateSetBlendEnable(&color, 0, true);
    dkCmdBufBindColorState(cmd, &color);
    DkBlendState blend;
    dkBlendStateDefaults(&blend);
    dkBlendStateSetFactors(&blend, DkBlendFactor_ConstColor, DkBlendFactor_Zero,
                           DkBlendFactor_One, DkBlendFactor_Zero);
    dkCmdBufBindBlendState(cmd, 0, &blend);
    const float dim = 95.0f / 255.0f;
    dkCmdBufSetBlendConst(cmd, dim, dim, dim, 1.0f);
    for (unsigned i = 0; i < DASH_GUTTERS; ++i) {
        DashboardRect r = d->gutter[i];
        if (!dashboard_clip(&r, clip)) continue;
        DkScissor scissor = {r.x, r.y, r.w, r.h};
        dkCmdBufSetScissors(cmd, 0, &scissor, 1);
        dkCmdBufDraw(cmd, DkPrimitive_Quads, 4, 1, 0, 0);
    }
    DkScissor original = {clip[0], clip[1], clip[2], clip[3]};
    dkCmdBufSetScissors(cmd, 0, &original, 1);
    dkColorStateSetBlendEnable(&color, 0, false);
    dkCmdBufBindColorState(cmd, &color);
}

static void draw(Video *v, const FramePlan *frame, Surface *output) {
    Submission *work = v->work;
    DkCmdBuf cmd = work->cmd;
    unsigned skip = POST_COUNT + 1;
    bool filtered = prepare_post(v, frame, &skip);
    // A software upload can be filtered or direct, as can an imported frame.
    // Include any allocation fallback made by prepare_post.
    v->timings.direct = !filtered;
    dkCmdBufBarrier(cmd, DkBarrier_Full, DkInvalidateFlags_Image | DkInvalidateFlags_Descriptors);
    DkRasterizerState raster;
    dkRasterizerStateDefaults(&raster);
    raster.cullMode = DkFace_None;
    dkCmdBufBindRasterizerState(cmd, &raster);
    DkDepthStencilState depth;
    dkDepthStencilStateDefaults(&depth);
    depth.depthTestEnable = depth.depthWriteEnable = false;
    dkCmdBufBindDepthStencilState(cmd, &depth);
    DkColorState color;
    dkColorStateDefaults(&color);
    dkCmdBufBindColorState(cmd, &color);
    DkColorWriteState mask;
    dkColorWriteStateDefaults(&mask);
    dkCmdBufBindColorWriteState(cmd, &mask);
    const DkVtxAttribState attr[] = {
        {.size = DkVtxAttribSize_3x32, .type = DkVtxAttribType_Float},
        {.offset = 12, .size = DkVtxAttribSize_2x32, .type = DkVtxAttribType_Float},
    };
    const DkVtxBufferState vertex = {sizeof(vertices[0]), 0};
    DkGpuAddr base = dkMemBlockGetGpuAddr(work->bindings.handle);
    dkCmdBufBindVtxBuffer(cmd, 0, base + VERTICES, sizeof(vertices));
    dkCmdBufBindVtxBufferState(cmd, &vertex, 1);
    dkCmdBufBindVtxAttribState(cmd, attr, 2);
    dkCmdBufBindImageDescriptorSet(cmd, base + IMAGES, POST_IMAGE + POST_COUNT);
    dkCmdBufBindSamplerDescriptorSet(cmd, base + SAMPLERS, 1);
    // Each report flushes deko3d's tiled cache. Limit instrumentation to
    // 10 Hz and never insert a CPU/GPU wait to collect it.
    const uint64_t now = armGetSystemTick();
    bool sample = !v->last_sample || armTicksToNs(now - v->last_sample) >= 100000000;
    DkGpuAddr reports = dkMemBlockGetGpuAddr(v->upload.handle) + work->reports_offset;
    if (sample) {
        v->last_sample = now;
        memset((uint8_t *)dkMemBlockGetCpuAddr(v->upload.handle) + work->reports_offset, 0,
               REPORTS * sizeof(Counter));
        dkCmdBufReportCounter(cmd, DkCounter_Timestamp, reports);
    }
    for (unsigned i = 0; i <= POST_COUNT; ++i) {
        const Pass *pass = &frame->passes[i == skip ? i + 1 : i];
        bool screen = !filtered || !pass->width || i == POST_COUNT;
        Surface *target = screen ? output : &v->work->post[i];
        bind_target(cmd, target, screen ? &frame->direct : NULL);
        unsigned shader = filtered ? pass->shader : DECODE;
        const DkShader *shaders[] = {&v->shaders[0], &v->shaders[shader]};
        dkCmdBufBindShaders(cmd, DkStageFlag_GraphicsMask, shaders, 2);
        if (i == 0) {
            unsigned y = work->source ? HW_IMAGE : 0;
            dkCmdBufBindTexture(cmd, DkStage_Fragment, 0, dkMakeTextureHandle(y, 0));
            dkCmdBufBindTexture(cmd, DkStage_Fragment, 1, dkMakeTextureHandle(y + 1, 0));
        } else {
            dkCmdBufBindTexture(cmd, DkStage_Fragment, 0, dkMakeTextureHandle(POST_IMAGE + i - 1, 0));
        }
        DkGpuAddr uniform = base + UNIFORMS + i * DK_UNIFORM_BUF_ALIGNMENT;
        const void *data = filtered ? (const void *)pass->constants : (const void *)frame->direct.uniform;
        uint32_t bytes = filtered ? pass->bytes : sizeof(frame->direct.uniform);
        dkCmdBufBindUniformBuffer(cmd, DkStage_Fragment, 0, uniform, DK_UNIFORM_BUF_ALIGNMENT);
        dkCmdBufPushConstants(cmd, uniform, DK_UNIFORM_BUF_ALIGNMENT, 0, bytes, data);
        // Intermediate passes need the full image for downstream filter taps.
        if (screen && v->overlay && v->overlay->dashboard[0])
            draw_gutters(cmd, &v->dashboard, frame->direct.scissor);
        else
            dkCmdBufDraw(cmd, DkPrimitive_Quads, 4, 1, 0, 0);
        if (sample) {
            work->stages[i] = shader == PRESENT && pass->constants[0][0] ? DITHER : shader;
            work->count = i + 1;
            dkCmdBufReportCounter(cmd, DkCounter_Timestamp, reports + work->count * sizeof(Counter));
        }
        if (screen) break;
        dkCmdBufBarrier(cmd, DkBarrier_Fragments, DkInvalidateFlags_Image);
    }
}

static void collect_counters(Video *v, Submission *s) {
    unsigned count = s->count;
    s->count = 0;
    if (!count) return;
    const volatile Counter *reports = (const volatile Counter *)(
        (const uint8_t *)dkMemBlockGetCpuAddr(v->upload.handle) + s->reports_offset);
    uint64_t start = reports[0].timestamp;
    if (!start) return;
    for (unsigned i = 0; i < count; ++i) {
        uint64_t end = reports[i + 1].timestamp;
        // Ignore incomplete reports, a counter reset or a stalled queue.
        if (end < start || end - start > dkNsToTimestamp(1000000000)) return;
        v->timings.duration_ns[i] = dkTimestampToNs(end - start);
        v->timings.stages[i] = s->stages[i];
        start = end;
    }
    v->timings.count = count;
    if (s->trace.id) {
        // Reuse the existing sampled counter pair, before the first pass
        // and after the last pass. Overlay and final copy costs are excluded.
        s->trace.gpu_start = reports[0].timestamp;
        s->trace.gpu_end = start;
    }
}

bool ar_video_take_gpu_trace(Video *v, GpuRow *out) {
    if (!gpu_trace_pop(&v->trace, out)) return false;
    // The clock query does not submit work or wait on a fence. Capture its
    // entire CPU bracket so downstream analysis can reject slow calibrations.
    uint64_t begin = armGetSystemTick();
    if (!v->trace.last_calibration || begin - v->trace.last_calibration >= armNsToTicks(1000000000)) {
        out->calibration_start = begin;
        out->calibration_gpu = dkDeviceGetCurrentTimestamp(v->device);
        out->calibration_end = armGetSystemTick();
        v->trace.last_calibration = begin;
    }
    return true;
}

void ar_video_timings(Video *v, Timings *out) {
    *out = v->timings;
    v->timings = (Timings){0};
}

// Owner thread only, immediately after a successful present. libnx caches
// numPendingBuffers > 1 on queue success. An acquired image (including a
// skipped selection) has no new queue response. Never query the compositor.
int ar_video_consumer_running_behind(const Video *v) {
    if (!v || !v->swapchain || v->acquired >= 0 || !v->slots[v->last].pending) return -1;
    NWindow *window = nwindowGetDefault();
    if (!window || !nwindowIsValid(window) || !window->is_connected || window->cur_slot >= 0) return -1;
    return nwindowIsConsumerRunningBehind(window);
}

// Swapchain image of the last successful submission. CPU state only.
int ar_video_last_image(const Video *v) {
    return v && v->swapchain ? v->shown : -1;
}

#include "prepare.h"

// Trial only. Owner calls once after a successful fresh Present, before any
// further preparation. The *previous* command slot is needed by the next draw.
// 1 permits one reservation, 0 leaves normal scheduling intact, -1 is fatal.
// This never retires work, touches the image-release fence or acquires an image.
int ar_video_trial_ready(Video *v) {
    if (!v || !v->queue || !v->swapchain || v->last > 1 ||
        dkQueueIsInErrorState(v->queue)) return -1;
    if (v->images != 3 || v->acquired >= 0 || v->deferred_wait ||
        v->overlap_unavailable || !v->slots[0].cmd || !v->slots[1].cmd ||
        !v->slots[v->last].pending) return 0;
    Submission *s = &v->slots[1 - v->last];
    if (!s->pending) return 0;
    VERIFY_OWNER(s);
    DkResult result = dkFenceWait(&s->fence, 0);
    if (dkQueueIsInErrorState(v->queue)) return -1;
    if (result == DkResult_Timeout) return 0;
    return result == DkResult_Success ? 1 : -1;
}

// Command lists retain their own surface until retirement. Two distinct
// readers imply two pending submissions, so only the oldest must retire.
static bool reading(Video *v, Surface *s) {
    return v->slots[0].layer == s || v->slots[1].layer == s;
}

int ar_video_overlay(Video *v, const uint8_t *rgba, uint32_t stride, const uint32_t *dst,
                     uint32_t w, uint32_t h, const uint64_t dashboard[DASH_PANELS]) {
    v->overlay = NULL;
    if (dashboard && (!rgba || !dashboard_layout(&v->dashboard, w, h, stride, dst,
            v->target[0].rect.width, v->target[0].rect.height))) dashboard = NULL;
    // Discard stale CPU metadata even for in-flight surfaces. Their backing
    // pixels and descriptors remain untouched until retirement.
    if (!dashboard)
        for (unsigned i = 0; i < SLOTS; ++i)
            memset(v->layers[i].dashboard, 0, sizeof(v->layers[i].dashboard));
    if (!rgba) {
        for (unsigned i = 0; i < SLOTS; ++i)
            if (!reading(v, &v->layers[i])) release_surface(&v->layers[i]);
        return 1;
    }
    Surface *s = NULL;
    for (unsigned i = 0; i < SLOTS; ++i) {
        Surface *candidate = &v->layers[i];
        if (reading(v, candidate)) continue;
        // Take the idle surface that needs the fewest panels. One without
        // both panels never matches, so its size is checked below as before.
        if (dashboard && candidate->dashboard[0]) {
            if (!s || dashboard_missing(dashboard, candidate->dashboard) <
                      dashboard_missing(dashboard, s->dashboard)) s = candidate;
            continue;
        }
        if (s && s->rect.width == w && s->rect.height == h) continue;
        s = candidate;
        if (!dashboard && s->rect.width == w && s->rect.height == h) break;
    }
    if (!s) {
        Submission *oldest = &v->slots[1 - v->last];
        s = oldest->layer;
        if (!retire_slot(v, oldest)) return -1;
    }
    REQUIRE_OWNER(s && !reading(v, s), 10, s);
    if (s->rect.width != w || s->rect.height != h) release_surface(s);
    if (!s->memory.handle && !surface(v, s, w, h, DkImageFormat_RGBA8_Unorm,
                               DkImageFlags_PitchLinear | DkImageFlags_Usage2DEngine)) {
        release_surface(s);
        return 0;
    }
    uint8_t *out = dkMemBlockGetCpuAddr(s->memory.handle);
    uint32_t pitch = overlay_pitch(w);
    dashboard_upload(&v->dashboard, dashboard, s->dashboard, out, pitch, rgba, stride, w, h);
    v->destination = (DkImageRect){dst[0], dst[1], 0, dst[2], dst[3], 1};
    v->overlay = s;
    return 1;
}

static void composite(Video *v, Surface *target) {
    Surface *s = v->overlay;
    v->work->layer = s;
    if (!s) return;
    // Finish all 3D work before the 2D engine reads the swapchain. Blend in
    // screen coordinates, including the bars left by Fit. Use nearest filtering
    // to avoid mixing RGB from fully transparent straight-alpha pixels.
    dkCmdBufBarrier(v->work->cmd, DkBarrier_Full, 0);
    if (s->dashboard[0]) {
        for (unsigned i = 0; i < DASH_PANELS; ++i) {
            DashboardRect r = v->dashboard.panel[i];
            DkImageRect rect = {r.x, r.y, 0, r.w, r.h, 1};
            dkCmdBufBlitImage(v->work->cmd, &s->view, &rect, &target->view, &rect,
                              DkBlitFlag_ModeBlit | DkBlitFlag_FilterNearest, 0);
        }
    } else {
        dkCmdBufBlitImage(v->work->cmd, &s->view, &s->rect, &target->view, &v->destination,
                          DkBlitFlag_ModeAlphaBlend | DkBlitFlag_FilterNearest, 0);
    }
    // The frame fence covers both reads of the overlay and writes to the target.
    dkCmdBufBarrier(v->work->cmd, DkBarrier_Full, 0);
}

// 1 = submitted, 0 = device error, 2 = stale. The probe runs after every
// blocking wait and immediately before the first GPU command, so an
// interrupted draw keeps its reserved image until the next submission.
static int submit(Video *v, const FramePlan *p, StaleProbe stale, const void *context, TraceTag tag) {
    // Only imported video can reuse the last queued target. CPU uploads,
    // recovery UI and the first frame after a menu always acquire normally.
    Submission *work = v->work;
    bool reusable = work->source && p && v->in_place && !v->copy_unavailable;
    if (reusable && can_update(v) && !work->completed.memory.handle) {
        // The renderer has a fixed output size. Allocate once per retired slot.
        const DkImageRect *r = &v->target[v->shown].rect;
        if (!surface(v, &work->completed, r->width, r->height, DkImageFormat_RGBA8_Unorm,
                     DkImageFlags_UsageRender | DkImageFlags_Usage2DEngine)) {
            // Stop retrying on each frame. Fall back to ordinary presentation.
            v->copy_unavailable = true;
            reusable = false;
        }
    }
    const bool update = reusable && can_update(v);
    if (!update && !acquire(v, false)) return 0;
    // Acquire waits for the display pipeline when every image is in use.
    if (stale && stale(context)) return 2;
    int slot = update ? v->shown : v->acquired;
    Surface *display = &v->target[slot];
    Surface *output = update ? &work->completed : display;
    if (p) draw(v, p, output);
    else bind_target(work->cmd, output, NULL);
    composite(v, output);
    if (update) {
        // composite already ends with a full barrier when a layer is present.
        // Never clear or blend into the displayed image. Only the finished
        // picture reaches it, in the same command list and before its fence.
        if (!v->overlay) dkCmdBufBarrier(work->cmd, DkBarrier_Full, 0);
        dkCmdBufCopyImage(work->cmd, &output->view, &output->rect,
                          &display->view, &display->rect, 0);
    }
    CAPTURE_OWNER(work);
    wait_reserved_image(v);
    const uint64_t start = armGetSystemTick();
    dkQueueSubmitCommands(v->queue, dkCmdBufFinishList(work->cmd));
    dkQueueSignalFence(v->queue, &work->fence, true);
    const uint64_t end = armGetSystemTick();
    v->timings.submit_ns = armTicksToNs(end - start);
    work->pending = true;
    v->last = (unsigned)(work - v->slots);
    if (dkQueueIsInErrorState(v->queue)) return 0;
    const uint64_t present = armGetSystemTick();
    atomic_store_explicit(&gpu_wait, 3, memory_order_relaxed);
    if (update) {
        // No Present to flush the work. Keep the submission fence and
        // decoder reference exactly as on the regular path.
        dkQueueFlush(v->queue);
        v->trace.acquired_at = v->trace.acquired_until = start;
        v->trace.reuses = 0;
    } else {
        dkQueuePresentImage(v->queue, v->swapchain, slot);
    }
    atomic_store_explicit(&gpu_wait, 0, memory_order_relaxed);
    finish_target(v, slot, reusable, update);
    const uint64_t done = armGetSystemTick();
    v->timings.present_ns = armTicksToNs(done - present);
    gpu_trace_submit(&v->trace, &work->trace, tag, v->last, slot, start, end, present, done);
    return !dkQueueIsInErrorState(v->queue) ? 1 : 0;
}

// 1 = submitted, 0 = device error, 2 = stale: the probe outlived a fence
// wait and nothing was submitted. An interrupted draw keeps its reserved
// image until the next submission.
int ar_video_present(Video *v, const uint8_t *y, const uint8_t *uv, const FramePlan *p,
                     StaleProbe stale, const void *context, TraceTag tag) {
    if (!retire(v)) return 0;
    // The retire fence may have outlived the caller's last validity check.
    if (stale && stale(context)) return 2;
    // Recovery UI uses the live swapchain without touching any decoder
    // allocation, import cache or video plane. Null plan means clear + blend.
    if (!p) {
        dkCmdBufClear(v->work->cmd);
        return submit(v, NULL, stale, context, tag);
    }
    if (v->pool) clear_cache(v);
    uint8_t *dst = dkMemBlockGetCpuAddr(v->upload.handle);
    memcpy(dst, y, v->y_size);
    memcpy(dst + v->uv_offset, uv, v->uv_size);
    dkCmdBufClear(v->work->cmd);
    for (int i = 0; i < 2; ++i) {
        DkCopyBuf src = {dkMemBlockGetGpuAddr(v->upload.handle) + (i ? v->uv_offset : 0), 0, 0};
        dkCmdBufCopyBufferToImage(v->work->cmd, &src, &v->plane[i].view, &v->plane[i].rect, 0);
    }
    return submit(v, p, stale, context, tag);
}

// The pool reference prevents decoder teardown from invalidating cached
// allocations. Never keep a picture checked out of the pool just for reuse.
static Import *import_frame(Video *v, const AVFrame *frame, uint32_t offset) {
    AVNVTegraMap *map = av_nvtegra_frame_get_fbuf_map(frame);
    const AVNVTegraFrame *hw = (const AVNVTegraFrame *)frame->buf[0]->data;
    trace_line("import_frame begin v=%p frame=%p map=%p hw_map_ref=%p offset=%u",
               v, frame, map, hw->map_ref, offset);
    // map_ref pins this exact allocation. The matching pool fixes the
    // dimensions, and ar_video_mapping revalidates the plane layout per use.
    for (unsigned i = 0; i < CACHE_SIZE; ++i) {
        Import *entry = &v->cache[i];
        if (entry->map_ref && entry->map_ref->data == hw->map_ref->data &&
            entry->offset == offset) {
            trace_line("import_frame cache hit v=%p entry=%p offset=%u", v, entry, offset);
            return entry;
        }
    }
    uint32_t size = av_nvtegra_map_get_size(map);
    DkImageLayout layouts[2];
    DkImageLayoutMaker maker;
    dkImageLayoutMakerDefaults(&maker, v->device);
    maker.flags = DkImageFlags_UsageVideo;
    for (int i = 0; i < 2; ++i) {
        maker.format = i ? DkImageFormat_RG8_Unorm : DkImageFormat_R8_Unorm;
        maker.dimensions[0] = v->plane[i].rect.width;
        maker.dimensions[1] = v->plane[i].rect.height;
        maker.dimensions[2] = 1;
        dkImageLayoutInitialize(&layouts[i], &maker);
    }
    if (offset > size || offset % dkImageLayoutGetAlignment(&layouts[1]) ||
        dkImageLayoutGetSize(&layouts[0]) > offset ||
        dkImageLayoutGetSize(&layouts[1]) > size - offset) return NULL;

    Import *entry = NULL;
    for (unsigned i = 0; i < CACHE_SIZE; ++i) {
        Import *candidate = &v->cache[v->evict];
        v->evict = (v->evict + 1) % CACHE_SIZE;
        if (candidate != v->slots[0].source && candidate != v->slots[1].source) {
            entry = candidate;
            break;
        }
    }
    if (!entry) return NULL;
    release_import(entry);
    entry->map_ref = av_buffer_ref(hw->map_ref);
    if (!entry->map_ref) return NULL;
    entry->offset = offset;
    DkMemBlockMaker block;
    dkMemBlockMakerDefaults(&block, v->device, size);
    block.flags = DkMemBlockFlags_Image | DkMemBlockFlags_CpuCached | DkMemBlockFlags_GpuCached;
    block.storage = av_nvtegra_map_get_addr(map);
    entry->block = dkMemBlockCreate(&block);
    trace_line("import_frame block created v=%p entry=%p block=%p size=%u",
               v, entry, entry->block, size);
    if (!entry->block) {
        release_import(entry);
        return NULL;
    }

    for (int i = 0; i < 2; ++i) {
        DkImage image;
        DkImageView view;
        dkImageInitialize(&image, &layouts[i], entry->block, i ? offset : 0);
        dkImageViewDefaults(&view, &image);
        dkImageDescriptorInitialize(&entry->images[i], &view, false, false);
    }
    return entry;
}

// Return 0 for a layout we cannot map, 1 for success, 2 for a picture the
// probe invalidated during a blocking wait (nothing submitted) and -1 for a
// device error.
int ar_video_present_nvtegra(Video *v, const AVFrame *frame, uint32_t offset, const FramePlan *p,
                             StaleProbe stale, const void *context, TraceTag tag) {
    bool changed = !v->pool || v->pool->data != frame->hw_frames_ctx->data;
    if (changed) v->seeded = false;
    if (changed)
        trace_line("present_nvtegra changed v=%p pool=%p ctx=%p", v, v->pool, frame->hw_frames_ctx->data);
    // Pool changes invalidate shared imports. Unprepared draws still need a full drain.
    if (changed || !prepared_for_submission(v)) {
        if (!retire(v)) {
            trace_line("present_nvtegra retire failed v=%p", v);
            return -1;
        }
        // The retire fence may have outlived the caller's last validity
        // check. Skip the submission instead of showing an obsolete picture.
        if (stale && stale(context)) {
            trace_line("present_nvtegra stale after retire v=%p", v);
            return 2;
        }
    }
    if (changed) {
        clear_cache(v);
        v->pool = av_buffer_ref(frame->hw_frames_ctx);
        if (!v->pool) {
            trace_line("present_nvtegra pool ref failed v=%p", v);
            return 0;
        }
    }
    Submission *work = v->work;
    VERIFY_OWNER(work);
    if (work->pending || work->held || work->source) return -1;
    Import *entry = import_frame(v, frame, offset);
    if (!entry) {
        trace_line("present_nvtegra import failed v=%p", v);
        return 0;
    }
    // The cache pins the mapping, but only buf[0] keeps this surface out
    // of the decoder's free pool. v->pool outlives every slot using it.
    // Keep just the surface until the GPU fence, without cloning metadata.
    work->held = av_buffer_ref(frame->buf[0]);
    if (!work->held) {
        trace_line("present_nvtegra surface ref failed v=%p", v);
        return 0;
    }
    work->source = entry;
    REQUIRE_OWNER(entry->block && entry->map_ref && v->pool &&
                  entry->map_ref->data == ((AVNVTegraFrame *)work->held->data)->map_ref->data,
                  12, work);
    uint8_t *binding = dkMemBlockGetCpuAddr(work->bindings.handle);
    DkImageDescriptor *images = (DkImageDescriptor *)(binding + IMAGES) + HW_IMAGE;
    memcpy(images, entry->images, sizeof(entry->images));
    dkCmdBufClear(work->cmd);
    int submitted = submit(v, p, stale, context, tag);
    // Acquisition failure or stale probe: no GPU reader. A queue error
    // after submission must keep the pin until channel teardown.
    if (!work->pending) {
        work->source = NULL;
        art_buffer_unref(&work->held);
    }
    if (!submitted) {
        trace_line("present_nvtegra submit failed v=%p", v);
    }
    return submitted ? submitted : -1;
}
