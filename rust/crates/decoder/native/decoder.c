// Keep FFmpeg structs on the C side of the ABI. No callbacks into Rust.
#include <errno.h>
#include <stdint.h>
#include <string.h>
#include <libavcodec/avcodec.h>
#include <libavutil/hwcontext.h>
#ifdef _WIN32
#define COBJMACROS
#include <libavutil/hwcontext_d3d11va.h>
#include <d3d11_4.h>
#endif
#include <libavutil/mem.h>
#include <libavutil/pixdesc.h>
#if defined(ARTEMIS_NVTEGRA) && defined(__SWITCH__)
#include <sys/stat.h>
#include "nvdec.h"
#define ARTEMIS_NVDEC_PROBE
#endif

typedef struct {
    AVCodecContext *ctx;
    AVPacket *packet;
#ifdef ARTEMIS_NVTEGRA
    AVFrame *spare;
#endif
#ifdef ARTEMIS_NVDEC_PROBE
    NvdecProbe nv;
#endif
    enum AVPixelFormat requested;
} Decoder;

typedef struct {
    int width, height, fps, threads, slice, low_delay, skip_grain, extra_frames;
} Options;

typedef struct {
    int width, height, format, space, jpeg, nvtegra;
    int depth, transfer;
    int64_t pts;
} Info;

static enum AVPixelFormat select_format(AVCodecContext *ctx, const enum AVPixelFormat *formats) {
    const Decoder *d = ctx->opaque;
    for (; *formats != AV_PIX_FMT_NONE; ++formats) {
        if (*formats == d->requested) return *formats;
    }
    return AV_PIX_FMT_NONE;
}

// Old frames can outlive a decoder across resize and reconnect. Serialize
// final releases with codec calls across generations, never with GPU waits.
#ifdef ARTEMIS_NVTEGRA
#include <switch/kernel/mutex.h>
#include <stdbool.h>
#include <stdatomic.h>
static Mutex codec_mutex;
static void codec_lock(void) { mutexLock(&codec_mutex); }
static void codec_unlock(void) { mutexUnlock(&codec_mutex); }

// Only one NVTEGRA device may be live in the streaming client. A retained
// frame or renderer pool can still own the device after the codec closes.
// Keep our own reference until all those users have finished. Access only
// under codec_mutex, including the final unref and the next device create.
static Decoder *nvtegra_owner;
static AVBufferRef *nvtegra_device;

static void release_idle_device(void) {
    if (!nvtegra_owner && nvtegra_device && av_buffer_get_ref_count(nvtegra_device) == 1)
        av_buffer_unref(&nvtegra_device);
}

static int open_nvtegra_device(Decoder *d) {
    release_idle_device();
    if (nvtegra_device) return AVERROR(EBUSY);
    int ret = av_hwdevice_ctx_create(&d->ctx->hw_device_ctx, AV_HWDEVICE_TYPE_NVTEGRA,
                                     NULL, NULL, 0);
    if (ret < 0) return ret;
    nvtegra_device = av_buffer_ref(d->ctx->hw_device_ctx);
    if (!nvtegra_device) return AVERROR(ENOMEM); // decoder_destroy releases the original
    nvtegra_owner = d;
    return 0;
}

// A hardware send can hold codec_mutex through the NVDEC wait. Accept at
// most one release of each kind during that call. NULL is closed, &open_slot
// is available, any other value is an owned reference. Closing and taking
// are one exchange, so even the last send cannot strand a late publication.
typedef _Atomic(void *) ReleaseSlot;
static char open_slot;
static ReleaseSlot retired_buffer, retired_frame;

#if ARTEMIS_FENCE_CHECKS && defined(__SWITCH__)
void ar_video_ownership_fault(unsigned reason, const void *object);
#endif

static bool offer_release(ReleaseSlot *slot, void *ref) {
    // Keep the idle path read-only. A send starting just after this check
    // can still take the ordinary synchronous path.
    if (atomic_load_explicit(slot, memory_order_relaxed) != &open_slot) return false;
    void *expected = &open_slot;
    return atomic_compare_exchange_strong_explicit(slot, &expected, ref,
                                                    memory_order_release, memory_order_relaxed);
}

static void *close_release(ReleaseSlot *slot) {
    void *ref = atomic_exchange_explicit(slot, NULL, memory_order_acquire);
    return ref == &open_slot ? NULL : ref;
}

void art_buffer_unref(AVBufferRef **ref) {
    if (!*ref) return;
    codec_lock();
    av_buffer_unref(ref);
    release_idle_device();
    codec_unlock();
}

// Only the renderer's completed GPU slot may transfer its surface reference.
// Cache, pool, rollback and destruction calls keep art_buffer_unref.
void art_retire_buffer(AVBufferRef **ref) {
    if (!*ref) return;
    if (offer_release(&retired_buffer, *ref)) {
        *ref = NULL;
        return;
    }
    art_buffer_unref(ref);
}
#else
static void codec_lock(void) {}
static void codec_unlock(void) {}
#endif

void art_frame_free(AVFrame **frame) {
    if (!*frame) return;
#ifdef ARTEMIS_NVTEGRA
    if ((*frame)->format == AV_PIX_FMT_NVTEGRA && offer_release(&retired_frame, *frame)) {
        *frame = NULL;
        return;
    }
#endif
    codec_lock();
    av_frame_free(frame);
#ifdef ARTEMIS_NVTEGRA
    release_idle_device();
#endif
    codec_unlock();
}

static void decoder_destroy(Decoder *d) {
    if (!d) return;
#ifdef ARTEMIS_NVTEGRA
    // The caller already holds the codec mutex.
    av_frame_free(&d->spare);
#endif
    avcodec_free_context(&d->ctx);
#ifdef ARTEMIS_NVTEGRA
    if (nvtegra_owner == d) {
        nvtegra_owner = NULL;
        release_idle_device();
    }
#endif
    av_packet_free(&d->packet);
    av_free(d);
}

void art_decoder_free(Decoder *d) {
    codec_lock();
    decoder_destroy(d);
    codec_unlock();
}

// Codec tags follow GameStream. Reject incompatible major versions before
// dereferencing any structure allocated by the linked libraries.
const AVCodec *art_codec(int format, int *slice) {
    if (AV_VERSION_MAJOR(avcodec_version()) != LIBAVCODEC_VERSION_MAJOR ||
        AV_VERSION_MAJOR(avutil_version()) != LIBAVUTIL_VERSION_MAJOR) return NULL;
    const AVCodec *codec = NULL;
    switch (format) {
#ifdef ARTEMIS_VITA
        // A by-ID lookup could select h264_vita despite disabled hardware.
        case 1: codec = avcodec_find_decoder_by_name("h264"); break;
#else
        case 1: codec = avcodec_find_decoder(AV_CODEC_ID_H264); break;
#endif
        case 0x100: case 0x200: codec = avcodec_find_decoder(AV_CODEC_ID_HEVC); break;
        case 0x1000: case 0x2000:
            codec = avcodec_find_decoder_by_name("libdav1d");
            if (!codec) codec = avcodec_find_decoder(AV_CODEC_ID_AV1);
            break;
    }
    if (codec) *slice = !!(codec->capabilities & AV_CODEC_CAP_SLICE_THREADS);
    return codec;
}

#ifdef ARTEMIS_VITA
// FFmpegVideoDecoder.cpp uses the VitaSDK sceVideodec-backed H.264 decoder.
// It has its own workers and does not accept an AVHWDeviceContext.
const AVCodec *art_vita_h264(void) {
    if (AV_VERSION_MAJOR(avcodec_version()) != LIBAVCODEC_VERSION_MAJOR ||
        AV_VERSION_MAJOR(avutil_version()) != LIBAVUTIL_VERSION_MAJOR) return NULL;
    return avcodec_find_decoder_by_name("h264_vita");
}
#endif

#ifdef _WIN32
// Decode on the renderer's device, so a picture never leaves GPU memory.
static int share_device(AVBufferRef **out, ID3D11Device *device) {
    static const GUID multithread = {0x9b7e4e00, 0x342c, 0x4106,
                                     {0xa1, 0x9f, 0x4f, 0x27, 0x04, 0xf6, 0x89, 0xf0}};
    // The renderer and the decoder use this device from different threads.
    ID3D11Multithread *guard = NULL;
    ID3D11DeviceContext *context = NULL;
    ID3D11Device_GetImmediateContext(device, &context);
    HRESULT hr = ID3D11DeviceContext_QueryInterface(context, &multithread, (void **)&guard);
    ID3D11DeviceContext_Release(context);
    if (FAILED(hr)) return AVERROR(ENOSYS);
    ID3D11Multithread_SetMultithreadProtected(guard, TRUE);
    ID3D11Multithread_Release(guard);
    AVBufferRef *ref = av_hwdevice_ctx_alloc(AV_HWDEVICE_TYPE_D3D11VA);
    if (!ref) return AVERROR(ENOMEM);
    AVD3D11VADeviceContext *hw = ((AVHWDeviceContext *)ref->data)->hwctx;
    // FFmpeg releases this reference with the device context.
    ID3D11Device_AddRef(device);
    hw->device = device;
    int ret = av_hwdevice_ctx_init(ref);
    if (ret < 0) av_buffer_unref(&ref);
    else *out = ref;
    return ret;
}
#endif

// Borrow the texture and slice of an 8-bit picture. Zero means download it.
int art_d3d11(const AVFrame *f, void **texture, int *slice) {
#ifdef _WIN32
    if (f->format != AV_PIX_FMT_D3D11 || !f->data[0]) return 0;
    D3D11_TEXTURE2D_DESC desc;
    ID3D11Texture2D_GetDesc((ID3D11Texture2D *)f->data[0], &desc);
    if (desc.Format != DXGI_FORMAT_NV12) return 0;
    *texture = f->data[0];
    *slice = (int)(intptr_t)f->data[1];
    return 1;
#else
    (void)f; (void)texture; (void)slice;
    return 0;
#endif
}

static int setup_device(Decoder *d, const AVCodec *codec, const char *name, void *shared) {
    enum AVHWDeviceType type = av_hwdevice_find_type_by_name(name);
    if (type == AV_HWDEVICE_TYPE_NONE) return AVERROR(ENOSYS);
    d->requested = AV_PIX_FMT_NONE;
#ifdef ARTEMIS_NVTEGRA
    if (type == AV_HWDEVICE_TYPE_NVTEGRA) {
        d->ctx->pix_fmt = d->requested = AV_PIX_FMT_NVTEGRA;
    }
#endif
    for (int i = 0; d->requested == AV_PIX_FMT_NONE; ++i) {
        const AVCodecHWConfig *cfg = avcodec_get_hw_config(codec, i);
        if (!cfg) return AVERROR(ENOSYS);
        if (cfg->device_type == type && (cfg->methods & AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX))
            d->requested = cfg->pix_fmt;
    }
    d->ctx->opaque = d;
    d->ctx->get_format = select_format;
#ifdef ARTEMIS_NVTEGRA
    if (type == AV_HWDEVICE_TYPE_NVTEGRA) return open_nvtegra_device(d);
#endif
#ifdef _WIN32
    if (shared) return share_device(&d->ctx->hw_device_ctx, shared);
#else
    (void)shared;
#endif
    return av_hwdevice_ctx_create(&d->ctx->hw_device_ctx, type, NULL, NULL, 0);
}

static int decoder_open(Decoder **out, const AVCodec *codec, const Options *o, const char *device,
                        void *shared) {
    Decoder *d = av_mallocz(sizeof(*d));
    if (!d) return AVERROR(ENOMEM);
    AVCodecContext *ctx = d->ctx = avcodec_alloc_context3(codec);
    d->packet = av_packet_alloc();
    if (!ctx || !d->packet) {
        decoder_destroy(d);
        return AVERROR(ENOMEM);
    }
    ctx->flags |= AV_CODEC_FLAG_OUTPUT_CORRUPT;
    ctx->flags2 |= AV_CODEC_FLAG2_SHOW_ALL | AV_CODEC_FLAG2_FAST;
#ifdef ARTEMIS_VITA
    // Ask sceVideodec for CPU-readable planes for the GLES2 renderer.
    if (codec->name && strcmp(codec->name, "h264_vita") == 0)
        ctx->pix_fmt = AV_PIX_FMT_NV12;
#endif
#ifdef ARTEMIS_NVTEGRA
    // Bound decoder allocations even when an SPS advertises larger dimensions
    // than SETUP. Rust also checks the individual output axes before upload.
    ctx->max_pixels = 4096 * 4096;
#endif
    ctx->width = o->width;
    ctx->height = o->height;
    ctx->framerate.num = o->fps;
    ctx->framerate.den = 1;
    ctx->thread_count = o->threads;
    ctx->thread_type = o->slice ? FF_THREAD_SLICE : FF_THREAD_FRAME;
    if (o->low_delay) ctx->flags |= AV_CODEC_FLAG_LOW_DELAY;
    AVDictionary *opts = NULL;
    int ret = 0;
    if (device) {
        ctx->extra_hw_frames = o->extra_frames;
        ret = setup_device(d, codec, device, shared);
    } else if (codec->id == AV_CODEC_ID_AV1) {
        ctx->thread_type = FF_THREAD_FRAME | FF_THREAD_SLICE;
        if (o->skip_grain) ret = av_dict_set(&opts, "apply_grain", "0", 0);
        if (ret >= 0 && o->low_delay) ret = av_dict_set(&opts, "max_frame_delay", "1", 0);
    }
    if (ret >= 0) ret = avcodec_open2(ctx, codec, &opts);
    av_dict_free(&opts);
    if (ret < 0) {
        decoder_destroy(d);
        return ret;
    }
    *out = d;
    return 0;
}

int art_decoder_open(Decoder **out, const AVCodec *codec, const Options *o, const char *device,
                     void *shared) {
#ifdef ARTEMIS_NVDEC_PROBE
    bool hold = false;
#if ARTEMIS_PRIVATE_TESTS
    struct stat marker;
    hold = device && codec->id == AV_CODEC_ID_HEVC && o->low_delay &&
        stat("sdmc:/switch/AriaNX/nvdec-startup-clock", &marker) == 0 && S_ISREG(marker.st_mode);
#endif
#endif
    codec_lock();
    int ret = decoder_open(out, codec, o, device, shared);
#ifdef ARTEMIS_NVDEC_PROBE
    if (!ret && (*out)->requested == AV_PIX_FMT_NVTEGRA && (*out)->ctx->hw_device_ctx) {
        AVHWDeviceContext *hw = (AVHWDeviceContext *)(*out)->ctx->hw_device_ctx->data;
        AVNVTegraDeviceContext *nv = hw->hwctx;
        (*out)->nv.channel = &nv->nvdec_channel;
        (*out)->nv.mode = hold ? NV_STARTUP : NV_AUTO;
    }
#endif
    codec_unlock();
    return ret;
}

// 0 = accepted, 1 = drain before resubmitting. av_new_packet supplies the
// required zero padding and independent refcounted storage.
int art_send(Decoder *d, const uint8_t *data, int len, int64_t pts) {
    AVPacket *pkt = d->packet;
    if (data) {
        int err = av_new_packet(pkt, len);
        if (err < 0) return err;
        memcpy(pkt->data, data, len);
        pkt->pts = pts;
    }
    codec_lock();
#ifdef ARTEMIS_NVTEGRA
    if (d->requested == AV_PIX_FMT_NVTEGRA) {
#if ARTEMIS_FENCE_CHECKS && defined(__SWITCH__)
        // The previous sender must drain both slots before unlocking.
        if (atomic_load(&retired_buffer) || atomic_load(&retired_frame))
            ar_video_ownership_fault(11, d);
#endif
        atomic_store(&retired_buffer, &open_slot);
        atomic_store(&retired_frame, &open_slot);
    }
#endif
#ifdef ARTEMIS_NVDEC_PROBE
    nv_current = &d->nv;
    nv_begin(nv_current);
#endif
    int ret = avcodec_send_packet(d->ctx, data ? pkt : NULL);
#ifdef ARTEMIS_NVDEC_PROBE
    nv_send_done(nv_current, ret);
    nv_current = NULL;
#endif
#ifdef ARTEMIS_NVTEGRA
    if (d->requested == AV_PIX_FMT_NVTEGRA) {
        // Drain before unlocking on success, EAGAIN, error and end of stream.
        AVBufferRef *buffer = close_release(&retired_buffer);
        AVFrame *frame = close_release(&retired_frame);
        if (buffer) av_buffer_unref(&buffer);
        if (frame) av_frame_free(&frame);
    }
#endif
    codec_unlock();
    av_packet_unref(pkt);
    return ret == AVERROR(EAGAIN) ? 1 : ret;
}

void art_flush(Decoder *d) {
    codec_lock();
    avcodec_flush_buffers(d->ctx);
    codec_unlock();
}

// A successful receive hands its reference to the Rust Frame owner.
int art_receive(Decoder *d, AVFrame **out) {
#ifdef ARTEMIS_NVTEGRA
    AVFrame *f = d->spare ? d->spare : av_frame_alloc();
#else
    AVFrame *f = av_frame_alloc();
#endif
    if (!f) return AVERROR(ENOMEM);
    codec_lock();
#ifdef ARTEMIS_NVDEC_PROBE
    nv_current = &d->nv;
#endif
    int ret = avcodec_receive_frame(d->ctx, f);
#ifdef ARTEMIS_NVDEC_PROBE
    nv_receive_done(nv_current, ret);
    nv_current = NULL;
#endif
#ifdef ARTEMIS_NVTEGRA
    // Reuse the empty frame from the trailing EAGAIN. Release even partial
    // output under the mutex and never retain a picture handed to Rust.
    if (ret < 0) av_frame_unref(f);
    d->spare = ret < 0 ? f : NULL;
#endif
    codec_unlock();
    if (ret < 0) {
#ifndef ARTEMIS_NVTEGRA
        art_frame_free(&f);
#endif
        if (ret == AVERROR(EAGAIN) || ret == AVERROR_EOF) return 0;
        return ret;
    }
    *out = f;
    return 1;
}

#ifdef ARTEMIS_NVDEC_PROBE
void art_nvdec_sample(const Decoder *d, uint32_t *out, unsigned width) {
    nv_sample(&d->nv, out, width);
}
#endif

void art_info(const AVFrame *f, Info *out) {
    out->width = f->width;
    out->height = f->height;
    out->pts = f->pts;
    out->jpeg = f->color_range == AVCOL_RANGE_JPEG;
    // A 10-bit container or a BT.2020 matrix alone does not imply HDR.
    switch (f->color_trc) {
        case AVCOL_TRC_SMPTE2084: out->transfer = 2084; break;
        case AVCOL_TRC_ARIB_STD_B67: out->transfer = 67; break;
        case AVCOL_TRC_BT709: out->transfer = 709; break;
        default: out->transfer = 0;
    }
    out->nvtegra = 0;
#ifdef ARTEMIS_NVTEGRA
    out->nvtegra = f->format == AV_PIX_FMT_NVTEGRA;
#endif
    switch (f->colorspace) {
        case AVCOL_SPC_BT709: out->space = 709; break;
        case AVCOL_SPC_BT2020_CL:
        case AVCOL_SPC_BT2020_NCL: out->space = 2020; break;
        default: out->space = 601;
    }
    const AVPixFmtDescriptor *desc = av_pix_fmt_desc_get(f->format);
    const AVPixFmtDescriptor *pixels = desc;
    if (f->hw_frames_ctx && f->hw_frames_ctx->data &&
        f->hw_frames_ctx->size >= sizeof(AVHWFramesContext)) {
        const AVHWFramesContext *hw = (const AVHWFramesContext *)f->hw_frames_ctx->data;
        pixels = av_pix_fmt_desc_get(hw->sw_format);
    }
    out->depth = pixels && pixels->nb_components ? pixels->comp[0].depth : 0;
    if (f->hw_frames_ctx || (desc && (desc->flags & AV_PIX_FMT_FLAG_HWACCEL))) {
        out->format = 0;
        return;
    }
    switch (f->format) {
        case AV_PIX_FMT_YUV420P: out->format = 1; break;
        case AV_PIX_FMT_YUVJ420P: out->format = 2; break;
        case AV_PIX_FMT_NV12: out->format = 3; break;
        case AV_PIX_FMT_YUV420P10LE: out->format = 4; break;
        case AV_PIX_FMT_P010LE: out->format = 5; break;
        default: out->format = -1;
    }
}

// Verify that the full strided extent belongs to this plane's backing buffer.
// Only initialized, visible row bytes are ever exposed as Rust slices.
const uint8_t *art_plane(AVFrame *f, int i, size_t bytes, size_t rows, int *stride) {
    AVBufferRef *buffer = av_frame_get_plane_buffer(f, i);
    if (!buffer || !f->data[i] || !rows || !bytes) return NULL;
    int64_t step = f->linesize[i];
    size_t pitch = (size_t)(step < 0 ? -step : step);
    uintptr_t base = (uintptr_t)buffer->data;
    uintptr_t start = (uintptr_t)f->data[i];
    if (start < base || start - base >= buffer->size || pitch < bytes) return NULL;
    size_t offset = start - base;
    size_t available = buffer->size - offset;
    if (available < bytes || rows - 1 > (step < 0 ? offset : available - bytes) / pitch)
        return NULL;
    *stride = f->linesize[i];
    return f->data[i];
}

int art_download(const AVFrame *src, int ten_bit, AVFrame **out) {
    if (!src->hw_frames_ctx) return AVERROR(ENOSYS);
    enum AVPixelFormat *formats = NULL;
    int ret = av_hwframe_transfer_get_formats(src->hw_frames_ctx,
        AV_HWFRAME_TRANSFER_DIRECTION_FROM, &formats, 0);
    if (ret < 0) return ret;
    // NVTEGRA direct presentation only accepts NV12. Other hardware frames
    // need a download in a layout the Rust packer understands. Never assume
    // a device can convert to a format it did not explicitly advertise.
    static const enum AVPixelFormat order[][5] = {
        {AV_PIX_FMT_NV12, AV_PIX_FMT_YUV420P, AV_PIX_FMT_YUVJ420P,
         AV_PIX_FMT_P010LE, AV_PIX_FMT_YUV420P10LE},
        {AV_PIX_FMT_P010LE, AV_PIX_FMT_YUV420P10LE,
         AV_PIX_FMT_NV12, AV_PIX_FMT_YUV420P, AV_PIX_FMT_YUVJ420P},
    };
    // A fallback download reads the shared hardware backend while the
    // decoder may still send and receive on the same context. Serialize
    // every transfer attempt with the codec calls, like frame retirement.
    codec_lock();
    ret = AVERROR(ENOSYS);
    for (size_t i = 0; i < sizeof(order[0]) / sizeof(order[0][0]); ++i) {
        enum AVPixelFormat fmt = order[!!ten_bit][i];
        const enum AVPixelFormat *p = formats;
        while (*p != AV_PIX_FMT_NONE && *p != fmt) ++p;
        if (*p == AV_PIX_FMT_NONE) continue;
        AVFrame *dst = av_frame_alloc();
        if (!dst) {
            ret = AVERROR(ENOMEM);
            break;
        }
        dst->format = fmt;
        ret = av_hwframe_transfer_data(dst, src, 0);
        if (ret >= 0) {
            ret = av_frame_copy_props(dst, src);
            if (ret >= 0) *out = dst;
            else av_frame_free(&dst);
            break;
        }
        av_frame_free(&dst);
        if (ret != AVERROR(ENOSYS) && ret != AVERROR(EINVAL)) break;
    }
    codec_unlock();
    av_free(formats);
    return ret;
}
