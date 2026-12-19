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

typedef struct {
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
    Surface target[2], plane[2];
    DkMemBlock commands, code, bindings, upload;
    DkShader shaders[2];
    DkMemBlock mapping;
    AVFrame *held;
    DkFence fence;
    bool pending;
    uint32_t y_size, uv_offset, uv_size;
} Video;

enum { VERTICES = 0, IMAGES = 256, HW_IMAGES = 384, SAMPLERS = 512, UNIFORMS = 768 };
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

static bool surface(Video *v, Surface *s, uint32_t w, uint32_t h, DkImageFormat format, uint32_t flags) {
    DkImageLayoutMaker maker;
    dkImageLayoutMakerDefaults(&maker, v->device);
    maker.format = format;
    maker.flags = flags;
    maker.dimensions[0] = w;
    maker.dimensions[1] = h;
    maker.dimensions[2] = 1;
    DkImageLayout layout;
    dkImageLayoutInitialize(&layout, &maker);
    s->memory = allocate(v, dkImageLayoutGetSize(&layout), DkMemBlockFlags_Image | DkMemBlockFlags_GpuCached);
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
    if (v->commands) dkMemBlockDestroy(v->commands);
    if (v->code) dkMemBlockDestroy(v->code);
    if (v->bindings) dkMemBlockDestroy(v->bindings);
    if (v->upload) dkMemBlockDestroy(v->upload);
    if (v->device) dkDeviceDestroy(v->device);
    free(v);
    return true;
}

Video *ar_video_open(uint32_t w, uint32_t h, uint32_t screen_w, uint32_t screen_h,
                     const uint8_t *vs, uint32_t vs_size, const uint8_t *fs, uint32_t fs_size) {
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
    v->code = allocate(v, vs_size + fs_size + DK_SHADER_CODE_UNUSABLE_SIZE, shared | DkMemBlockFlags_Code);
    v->bindings = allocate(v, 1024, shared);
    v->upload = allocate(v, v->uv_offset + v->uv_size, DkMemBlockFlags_CpuUncached | DkMemBlockFlags_GpuUncached);
    if (!v->commands || !v->code || !v->bindings || !v->upload) goto fail;
    dkCmdBufAddMemory(v->cmd, v->commands, 0, dkMemBlockGetSize(v->commands));

    uint8_t *code = dkMemBlockGetCpuAddr(v->code);
    memcpy(code, vs, vs_size);
    memcpy(code + vs_size, fs, fs_size);
    DkShaderMaker sm;
    for (int i = 0; i < 2; ++i) {
        dkShaderMakerDefaults(&sm, v->code, i ? vs_size : 0);
        dkShaderInitialize(&v->shaders[i], &sm);
        if (!dkShaderIsValid(&v->shaders[i])) goto fail;
    }

    const uint32_t flags = DkImageFlags_BlockLinear;
    if (!surface(v, &v->plane[0], w, h, DkImageFormat_R8_Unorm, flags) ||
        !surface(v, &v->plane[1], cw, ch, DkImageFormat_RG8_Unorm, flags)) goto fail;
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
                     DkImageFlags_UsageRender | DkImageFlags_UsagePresent)) goto fail;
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

static void draw(Video *v, const Draw *p, int slot) {
    DkCmdBuf cmd = v->cmd;
    Surface *target = &v->target[slot];
    dkCmdBufBindRenderTarget(cmd, &target->view, NULL);
    DkViewport screen = {0, 0, target->rect.width, target->rect.height, 0, 1};
    dkCmdBufSetViewports(cmd, 0, &screen, 1);
    DkScissor full = {0, 0, target->rect.width, target->rect.height};
    dkCmdBufSetScissors(cmd, 0, &full, 1);
    dkCmdBufClearColorFloat(cmd, 0, DkColorMask_RGBA, 0, 0, 0, 1);
    DkViewport view = {p->viewport[0], p->viewport[1], p->viewport[2], p->viewport[3], 0, 1};
    DkScissor clip = {p->scissor[0], p->scissor[1], p->scissor[2], p->scissor[3]};
    dkCmdBufSetViewports(cmd, 0, &view, 1);
    dkCmdBufSetScissors(cmd, 0, &clip, 1);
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
    const DkShader *shaders[] = {&v->shaders[0], &v->shaders[1]};
    dkCmdBufBindShaders(cmd, DkStageFlag_GraphicsMask, shaders, 2);
    const DkVtxAttribState attr[] = {
        {.size = DkVtxAttribSize_3x32, .type = DkVtxAttribType_Float},
        {.offset = 12, .size = DkVtxAttribSize_2x32, .type = DkVtxAttribType_Float},
    };
    const DkVtxBufferState vertex = {sizeof(vertices[0]), 0};
    DkGpuAddr base = dkMemBlockGetGpuAddr(v->bindings);
    dkCmdBufBindVtxBuffer(cmd, 0, base + VERTICES, sizeof(vertices));
    dkCmdBufBindVtxBufferState(cmd, &vertex, 1);
    dkCmdBufBindVtxAttribState(cmd, attr, 2);
    dkCmdBufBindImageDescriptorSet(cmd, base + (v->mapping ? HW_IMAGES : IMAGES), 2);
    dkCmdBufBindSamplerDescriptorSet(cmd, base + SAMPLERS, 1);
    dkCmdBufBindTexture(cmd, DkStage_Fragment, 0, dkMakeTextureHandle(0, 0));
    dkCmdBufBindTexture(cmd, DkStage_Fragment, 1, dkMakeTextureHandle(1, 0));
    dkCmdBufBindUniformBuffer(cmd, DkStage_Fragment, 0, base + UNIFORMS, DK_UNIFORM_BUF_ALIGNMENT);
    dkCmdBufPushConstants(cmd, base + UNIFORMS, DK_UNIFORM_BUF_ALIGNMENT, 0, sizeof(p->uniform), p->uniform);
    dkCmdBufDraw(cmd, DkPrimitive_Quads, 4, 1, 0, 0);
}

static bool retire(Video *v) {
    if (dkQueueIsInErrorState(v->queue)) return false;
    if (v->pending && dkFenceWait(&v->fence, 1000000000LL) != DkResult_Success) return false;
    v->pending = false;
    release_mapping(v);
    return true;
}

static bool submit(Video *v, const Draw *p) {
    int slot = dkQueueAcquireImage(v->queue, v->swapchain);
    if ((unsigned)slot >= 2) return false;
    dkCmdBufBarrier(v->cmd, DkBarrier_Full, DkInvalidateFlags_Image | DkInvalidateFlags_Descriptors);
    draw(v, p, slot);
    dkQueueSubmitCommands(v->queue, dkCmdBufFinishList(v->cmd));
    dkQueueSignalFence(v->queue, &v->fence, true);
    v->pending = true;
    if (dkQueueIsInErrorState(v->queue)) return false;
    dkQueuePresentImage(v->queue, v->swapchain, slot);
    return !dkQueueIsInErrorState(v->queue);
}

bool ar_video_present(Video *v, const uint8_t *y, const uint8_t *uv, const Draw *p) {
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
int ar_video_present_nvtegra(Video *v, const AVFrame *frame, uint32_t offset, const Draw *p) {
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
    DkImageDescriptor *images = (DkImageDescriptor *)(binding + HW_IMAGES);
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
