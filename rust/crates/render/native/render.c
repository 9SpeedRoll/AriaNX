// deko3d owns opaque image layouts, command descriptors and queue synchronization.
// Geometry, color transforms, embedded shaders and session ownership live in Rust.
#include <switch.h>
#include <deko3d.h>
#include <libavutil/hwcontext_nvtegra.h>
#include <stdlib.h>
#include <string.h>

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
} Timings;
_Static_assert(sizeof(Counter) == 16, "deko3d counter layout");
_Static_assert(sizeof(Timings) == 64 && offsetof(Timings, duration_ns) == 32, "Rust timings ABI");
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
    void *storage;
    DkImage image;
    DkImageView view;
    DkMemBlock memory;
    DkImageRect rect;
} Surface;

typedef struct {
    DkDevice device;
    DkQueue queue;
    DkCmdBuf cmd;
    DkSwapchain swapchain;
    Surface target[2], plane[2], post[POST_COUNT], overlay;
    DkMemBlock commands, code, bindings, upload;
    DkShader shaders[SHADER_COUNT];
    DkMemBlock mapping;
    AVFrame *held;
    DkFence fence;
    bool pending;
    uint32_t y_size, uv_offset, uv_size;
    // The pending command buffer owns the report slots through its fence.
    uint32_t reports_offset, stages[MAX_PASSES], count;
    uint64_t last_sample;
    Timings timings;
} Video;

enum { VERTICES = 0, IMAGES = 256, SAMPLERS = 512, UNIFORMS = 768 };
enum { HW_IMAGE = 2, POST_IMAGE = 4 };
_Static_assert(IMAGES + (POST_IMAGE + POST_COUNT) * sizeof(DkImageDescriptor) <= SAMPLERS, "descriptor layout");
static const float vertices[4][5] = {
    {-1,  1, 0, 0, 0}, {-1, -1, 0, 0, 1},
    { 1, -1, 0, 1, 1}, { 1,  1, 0, 1, 0},
};

static DkMemBlock allocate(Video *v, uint32_t size, uint32_t flags) {
    DkMemBlockMaker maker;
    dkMemBlockMakerDefaults(&maker, v->device, (size + DK_MEMBLOCK_ALIGNMENT - 1) & ~(DK_MEMBLOCK_ALIGNMENT - 1));
    maker.flags = flags;
    return dkMemBlockCreate(&maker);
}

static uint32_t overlay_pitch(uint32_t width) {
    // Pitch-linear RGBA8 rows must begin on a 2D engine stride boundary.
    return (width * 4 + DK_IMAGE_LINEAR_STRIDE_ALIGNMENT - 1) & ~(DK_IMAGE_LINEAR_STRIDE_ALIGNMENT - 1);
}

static bool surface(Video *v, Surface *s, uint32_t w, uint32_t h, DkImageFormat format,
                    uint32_t flags, bool optional) {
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
    if (optional) {
        // Reserve the large optional allocation outside the SDK so ordinary
        // heap pressure can fall back to direct presentation.
        bytes = (bytes + DK_MEMBLOCK_ALIGNMENT - 1) & ~(DK_MEMBLOCK_ALIGNMENT - 1);
        s->storage = aligned_alloc(DK_MEMBLOCK_ALIGNMENT, bytes);
        if (!s->storage) return false;
        DkMemBlockMaker block;
        dkMemBlockMakerDefaults(&block, v->device, bytes);
        block.flags = access;
        block.storage = s->storage;
        s->memory = dkMemBlockCreate(&block);
    } else {
        s->memory = allocate(v, bytes, access);
    }
    if (!s->memory) return false;
    dkImageInitialize(&s->image, &layout, s->memory, 0);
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
        !frame->buf[0]->data || frame->buf[0]->size < sizeof(AVNVTegraFrame) ||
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

// A mapping is valid only while the corresponding FFmpeg buffer is owned.
// Retire the alias first, after a fence or after the entire queue has stopped.
static void release_mapping(Video *v) {
    if (v->mapping) {
        dkMemBlockDestroy(v->mapping);
        v->mapping = NULL;
    }
    if (v->held) av_frame_free(&v->held);
}

static void release_optional(Surface *s) {
    if (s->memory) dkMemBlockDestroy(s->memory);
    free(s->storage);
    *s = (Surface){0};
}

// False transfers nothing. In particular, never destroy a healthy queue with
// an outstanding timed-out fence: deko3d's destructor calls waitIdle internally.
// Once the last draw completes, the SDK still controls its final channel drain.
bool ar_video_close(Video *v, int64_t timeout_ns) {
    if (!v) return true;
    if (v->pending && !dkQueueIsInErrorState(v->queue) &&
        dkFenceWait(&v->fence, timeout_ns) != DkResult_Success) return false;
    // Closing an errored queue stops its channel before any backing memory
    // (including the shared FFmpeg mapping) is released.
    if (v->queue) dkQueueDestroy(v->queue);
    if (v->swapchain) dkSwapchainDestroy(v->swapchain);
    if (v->cmd) dkCmdBufDestroy(v->cmd);
    release_mapping(v);
    for (int i = 0; i < 2; ++i) {
        if (v->target[i].memory) dkMemBlockDestroy(v->target[i].memory);
        if (v->plane[i].memory) dkMemBlockDestroy(v->plane[i].memory);
    }
    for (unsigned i = 0; i < POST_COUNT; ++i) release_optional(&v->post[i]);
    release_optional(&v->overlay);
    if (v->commands) dkMemBlockDestroy(v->commands);
    if (v->code) dkMemBlockDestroy(v->code);
    if (v->bindings) dkMemBlockDestroy(v->bindings);
    if (v->upload) dkMemBlockDestroy(v->upload);
    if (v->device) dkDeviceDestroy(v->device);
    free(v);
    return true;
}

Video *ar_video_open(uint32_t w, uint32_t h, uint32_t screen_w, uint32_t screen_h,
                     const Shader *shaders, uint32_t count) {
    if (count != SHADER_COUNT) return NULL;
    uint32_t code_size = DK_SHADER_CODE_UNUSABLE_SIZE;
    for (unsigned i = 0; i < count; ++i) {
        if (!shaders[i].len || shaders[i].len % DK_SHADER_CODE_ALIGNMENT ||
            shaders[i].len > UINT32_MAX - DK_MEMBLOCK_ALIGNMENT - code_size) return NULL;
        code_size += shaders[i].len;
    }
    Video *v = calloc(1, sizeof(*v));
    if (!v) return NULL;
    DkDeviceMaker dm;
    dkDeviceMakerDefaults(&dm);
    if (!(v->device = dkDeviceCreate(&dm))) goto fail;
    DkQueueMaker qm;
    dkQueueMakerDefaults(&qm, v->device);
    if (!(v->queue = dkQueueCreate(&qm))) goto fail;
    DkCmdBufMaker cm;
    dkCmdBufMakerDefaults(&cm, v->device);
    if (!(v->cmd = dkCmdBufCreate(&cm))) goto fail;

    const uint32_t shared = DkMemBlockFlags_CpuUncached | DkMemBlockFlags_GpuCached;
    const uint32_t cw = (w + 1) / 2, ch = (h + 1) / 2;
    v->y_size = w * h;
    v->uv_offset = (v->y_size + 255) & ~255u;
    v->uv_size = 2 * cw * ch;
    v->commands = allocate(v, 65536, shared);
    v->code = allocate(v, code_size, shared | DkMemBlockFlags_Code);
    v->bindings = allocate(v, UNIFORMS + (POST_COUNT + 1) * DK_UNIFORM_BUF_ALIGNMENT, shared);
    // The upload block is uncached on both processors. Reserve five aligned
    // counter slots beyond its last visible chroma byte.
    v->reports_offset = (v->uv_offset + v->uv_size + 15) & ~15u;
    v->upload = allocate(v, v->reports_offset + REPORTS * sizeof(Counter),
                         DkMemBlockFlags_CpuUncached | DkMemBlockFlags_GpuUncached);
    if (!v->commands || !v->code || !v->bindings || !v->upload) goto fail;
    dkCmdBufAddMemory(v->cmd, v->commands, 0, dkMemBlockGetSize(v->commands));

    uint8_t *code = dkMemBlockGetCpuAddr(v->code);
    uint32_t cursor = 0;
    DkShaderMaker sm;
    for (unsigned i = 0; i < count; ++i) {
        memcpy(code + cursor, shaders[i].data, shaders[i].len);
        dkShaderMakerDefaults(&sm, v->code, cursor);
        dkShaderInitialize(&v->shaders[i], &sm);
        if (!dkShaderIsValid(&v->shaders[i]) ||
            dkShaderGetStage(&v->shaders[i]) != (i ? DkStage_Fragment : DkStage_Vertex)) goto fail;
        cursor += shaders[i].len;
    }

    const uint32_t flags = DkImageFlags_BlockLinear;
    if (!surface(v, &v->plane[0], w, h, DkImageFormat_R8_Unorm, flags, false) ||
        !surface(v, &v->plane[1], cw, ch, DkImageFormat_RG8_Unorm, flags, false)) goto fail;
    uint8_t *binding = dkMemBlockGetCpuAddr(v->bindings);
    memcpy(binding + VERTICES, vertices, sizeof(vertices));
    DkImageDescriptor *images = (DkImageDescriptor *)(binding + IMAGES);
    for (int i = 0; i < 2; ++i)
        dkImageDescriptorInitialize(&images[i], &v->plane[i].view, false, false);
    DkSampler sampler;
    dkSamplerDefaults(&sampler);
    sampler.minFilter = sampler.magFilter = DkFilter_Linear;
    for (int i = 0; i < 3; ++i) sampler.wrapMode[i] = DkWrapMode_ClampToEdge;
    dkSamplerDescriptorInitialize((DkSamplerDescriptor *)(binding + SAMPLERS), &sampler);

    const DkImage *targets[2];
    for (int i = 0; i < 2; ++i) {
        if (!surface(v, &v->target[i], screen_w, screen_h, DkImageFormat_RGBA8_Unorm,
                     DkImageFlags_UsageRender | DkImageFlags_UsagePresent |
                     DkImageFlags_Usage2DEngine, false)) goto fail;
        targets[i] = &v->target[i].image;
    }
    DkSwapchainMaker swap;
    dkSwapchainMakerDefaults(&swap, v->device, nwindowGetDefault(), targets, 2);
    if (!(v->swapchain = dkSwapchainCreate(&swap))) goto fail;
    return v;
fail:
    ar_video_close(v, 0);
    return NULL;
}

// Called only after retiring the preceding frame. Reuse matching targets, and
// release obsolete sizes before allocating replacements for e.g. rotation.
static bool prepare_post(Video *v, const FramePlan *frame, unsigned *skip) {
    for (unsigned i = 0; i < POST_COUNT; ++i) {
        Surface *s = &v->post[i];
        const Pass *pass = &frame->passes[i];
        if (pass->width != s->rect.width || pass->height != s->rect.height)
            release_optional(s);
    }
    if (!frame->passes[0].shader) return false;

    uint8_t *base = dkMemBlockGetCpuAddr(v->bindings);
    DkImageDescriptor *images = (DkImageDescriptor *)(base + IMAGES);
    for (unsigned i = 0; i < POST_COUNT; ++i) {
        const Pass *p = &frame->passes[i];
        if (!p->width) break;
        Surface *s = &v->post[i];
        if (s->memory) continue;
        if (!surface(v, s, p->width, p->height, DkImageFormat_RGBA8_Unorm,
                     DkImageFlags_UsageRender, true)) {
            // RCAS is optional. Its successor is always the presentation pass,
            // which can sample the preceding RGB target directly.
            if (i && p->shader == RCAS && !frame->passes[i + 1].width) {
                release_optional(s);
                *skip = i;
                return true;
            }
            for (unsigned j = 0; j < POST_COUNT; ++j) release_optional(&v->post[j]);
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

static void draw(Video *v, const FramePlan *frame, int slot) {
    DkCmdBuf cmd = v->cmd;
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
    DkGpuAddr base = dkMemBlockGetGpuAddr(v->bindings);
    dkCmdBufBindVtxBuffer(cmd, 0, base + VERTICES, sizeof(vertices));
    dkCmdBufBindVtxBufferState(cmd, &vertex, 1);
    dkCmdBufBindVtxAttribState(cmd, attr, 2);
    dkCmdBufBindImageDescriptorSet(cmd, base + IMAGES, POST_IMAGE + POST_COUNT);
    dkCmdBufBindSamplerDescriptorSet(cmd, base + SAMPLERS, 1);
    // Each report flushes deko3d's tiled cache. Limit instrumentation to
    // 10 Hz and never insert a CPU/GPU wait to collect it.
    const uint64_t now = armGetSystemTick();
    bool sample = !v->last_sample || armTicksToNs(now - v->last_sample) >= 100000000;
    DkGpuAddr reports = dkMemBlockGetGpuAddr(v->upload) + v->reports_offset;
    if (sample) {
        v->last_sample = now;
        memset((uint8_t *)dkMemBlockGetCpuAddr(v->upload) + v->reports_offset, 0,
               REPORTS * sizeof(Counter));
        dkCmdBufReportCounter(cmd, DkCounter_Timestamp, reports);
    }
    for (unsigned i = 0; i <= POST_COUNT; ++i) {
        const Pass *pass = &frame->passes[i == skip ? i + 1 : i];
        bool screen = !filtered || !pass->width || i == POST_COUNT;
        Surface *target = screen ? &v->target[slot] : &v->post[i];
        bind_target(cmd, target, screen ? &frame->direct : NULL);
        unsigned shader = filtered ? pass->shader : DECODE;
        const DkShader *shaders[] = {&v->shaders[0], &v->shaders[shader]};
        dkCmdBufBindShaders(cmd, DkStageFlag_GraphicsMask, shaders, 2);
        if (i == 0) {
            unsigned y = v->mapping ? HW_IMAGE : 0;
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
        dkCmdBufDraw(cmd, DkPrimitive_Quads, 4, 1, 0, 0);
        if (sample) {
            v->stages[i] = shader == PRESENT && pass->constants[0][0] ? DITHER : shader;
            v->count = i + 1;
            dkCmdBufReportCounter(cmd, DkCounter_Timestamp, reports + v->count * sizeof(Counter));
        }
        if (screen) break;
        dkCmdBufBarrier(cmd, DkBarrier_Fragments, DkInvalidateFlags_Image);
    }
}

static void collect_counters(Video *v) {
    v->timings.count = 0;
    unsigned count = v->count;
    v->count = 0;
    if (!count) return;
    const volatile Counter *reports = (const volatile Counter *)(
        (const uint8_t *)dkMemBlockGetCpuAddr(v->upload) + v->reports_offset);
    uint64_t start = reports[0].timestamp;
    if (!start) return;
    for (unsigned i = 0; i < count; ++i) {
        uint64_t end = reports[i + 1].timestamp;
        // Ignore incomplete reports, a counter reset or a stalled queue.
        if (end < start || end - start > dkNsToTimestamp(1000000000)) return;
        v->timings.duration_ns[i] = dkTimestampToNs(end - start);
        v->timings.stages[i] = v->stages[i];
        start = end;
    }
    v->timings.count = count;
}

void ar_video_timings(const Video *v, Timings *out) {
    *out = v->timings;
}

static bool retire(Video *v) {
    if (dkQueueIsInErrorState(v->queue)) return false;
    if (v->pending) {
        if (dkFenceWait(&v->fence, 1000000000LL) != DkResult_Success ||
            dkQueueIsInErrorState(v->queue)) return false;
        // An overlay upload may retire the frame before the next draw. A
        // second retire with no new submission must preserve this sample.
        collect_counters(v);
    }
    v->pending = false;
    release_mapping(v);
    return true;
}

// Called on the UI thread only when overlay content changes. Keep one linear
// GPU-readable surface, never the caller's pointer. The next frame can reuse
// the image directly without a CPU upload or an extra graphics shader.
int ar_video_overlay(Video *v, const uint8_t *rgba, uint32_t w, uint32_t h) {
    Surface *s = &v->overlay;
    if (!rgba && !s->memory) return 1;
    if (!retire(v)) return -1;
    if (!rgba || w != s->rect.width || h != s->rect.height)
        release_optional(s);
    if (!rgba) return 1;
    if (!s->memory && !surface(v, s, w, h, DkImageFormat_RGBA8_Unorm,
                               DkImageFlags_PitchLinear | DkImageFlags_Usage2DEngine, true)) {
        release_optional(s);
        return 0;
    }

    uint8_t *dst = dkMemBlockGetCpuAddr(s->memory);
    uint32_t line = w * 4, pitch = overlay_pitch(w);
    if (line == pitch) {
        memcpy(dst, rgba, line * h);
    } else {
        for (uint32_t y = 0; y < h; ++y) {
            memcpy(dst + y * pitch, rgba + y * line, line);
            memset(dst + y * pitch + line, 0, pitch - line);
        }
    }
    return 1;
}

static void composite(Video *v, Surface *target) {
    Surface *s = &v->overlay;
    if (!s->memory) return;
    // Finish all 3D work before the 2D engine reads the swapchain. Blend in
    // screen coordinates, including the bars left by Fit. Use nearest filtering
    // to avoid mixing RGB from fully transparent straight-alpha pixels.
    dkCmdBufBarrier(v->cmd, DkBarrier_Full, 0);
    dkCmdBufBlitImage(v->cmd, &s->view, &s->rect, &target->view, &target->rect,
                      DkBlitFlag_ModeAlphaBlend | DkBlitFlag_FilterNearest, 0);
    // The frame fence covers both reads of the overlay and writes to the target.
    dkCmdBufBarrier(v->cmd, DkBarrier_Full, 0);
}

static bool submit(Video *v, const FramePlan *p) {
    int slot = dkQueueAcquireImage(v->queue, v->swapchain);
    if ((unsigned)slot >= 2) return false;
    draw(v, p, slot);
    composite(v, &v->target[slot]);
    const uint64_t start = armGetSystemTick();
    dkQueueSubmitCommands(v->queue, dkCmdBufFinishList(v->cmd));
    dkQueueSignalFence(v->queue, &v->fence, true);
    v->timings.submit_ns = armTicksToNs(armGetSystemTick() - start);
    v->pending = true;
    if (dkQueueIsInErrorState(v->queue)) return false;
    dkQueuePresentImage(v->queue, v->swapchain, slot);
    return !dkQueueIsInErrorState(v->queue);
}

bool ar_video_present(Video *v, const uint8_t *y, const uint8_t *uv, const FramePlan *p) {
    if (!retire(v)) return false;
    uint8_t *dst = dkMemBlockGetCpuAddr(v->upload);
    memcpy(dst, y, v->y_size);
    memcpy(dst + v->uv_offset, uv, v->uv_size);
    dkCmdBufClear(v->cmd);
    for (int i = 0; i < 2; ++i) {
        DkCopyBuf src = {dkMemBlockGetGpuAddr(v->upload) + (i ? v->uv_offset : 0), 0, 0};
        dkCmdBufCopyBufferToImage(v->cmd, &src, &v->plane[i].view, &v->plane[i].rect, 0);
    }
    return submit(v, p);
}

// Return 0 for a layout we cannot map, 1 for success and -1 for a device error.
int ar_video_present_nvtegra(Video *v, const AVFrame *frame, uint32_t offset, const FramePlan *p) {
    AVNVTegraMap *map = av_nvtegra_frame_get_fbuf_map(frame);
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
        dkImageLayoutGetSize(&layouts[1]) > size - offset) return 0;
    if (!retire(v)) return -1;

    v->held = av_frame_clone(frame);
    if (!v->held) return 0;
    DkMemBlockMaker block;
    dkMemBlockMakerDefaults(&block, v->device, size);
    block.flags = DkMemBlockFlags_Image | DkMemBlockFlags_CpuCached | DkMemBlockFlags_GpuCached;
    block.storage = av_nvtegra_map_get_addr(map);
    v->mapping = dkMemBlockCreate(&block);
    if (!v->mapping) {
        release_mapping(v);
        return 0;
    }

    // Queue flush invalidates CPU-written descriptors. Preserve the first
    // descriptor pair for software fallback and update the second pair here.
    uint8_t *binding = dkMemBlockGetCpuAddr(v->bindings);
    DkImageDescriptor *images = (DkImageDescriptor *)(binding + IMAGES) + HW_IMAGE;
    for (int i = 0; i < 2; ++i) {
        DkImage image;
        DkImageView view;
        dkImageInitialize(&image, &layouts[i], v->mapping, i ? offset : 0);
        dkImageViewDefaults(&view, &image);
        dkImageDescriptorInitialize(&images[i], &view, false, false);
    }
    dkCmdBufClear(v->cmd);
    return submit(v, p) ? 1 : -1;
}
