// Standalone desktop test of the Switch shim. Mock only the hardware
// transfer calls. Frame allocation, metadata and ownership use FFmpeg.
// The mutex header is the tests/switch/kernel shim: it exposes codec_locked
// so every transfer can be verified to run under the codec mutex.
#include <assert.h>
#include <errno.h>
#include <libavutil/hwcontext.h>
#include <libavutil/mem.h>
#include <switch/kernel/mutex.h>

static enum AVPixelFormat listed[4], reject;
static int failure, calls;

static int test_formats(AVBufferRef *ref, enum AVHWFrameTransferDirection direction,
                        enum AVPixelFormat **formats, int flags) {
    assert(ref && direction == AV_HWFRAME_TRANSFER_DIRECTION_FROM && flags == 0);
    *formats = av_mallocz(sizeof(listed));
    assert(*formats);
    for (int i = 0; i < 4; ++i) (*formats)[i] = listed[i];
    return 0;
}

static int test_transfer(AVFrame *dst, const AVFrame *src, int flags) {
    assert(src->hw_frames_ctx && flags == 0);
    // A fallback download can overlap decoding. It must never touch the
    // shared hardware backend outside the codec mutex.
    assert(codec_locked);
    ++calls;
    return dst->format == reject ? failure : 0;
}

#define av_hwframe_transfer_get_formats test_formats
#define av_hwframe_transfer_data test_transfer
#include "../native/decoder.c"

int main(void) {
    AVFrame *src = av_frame_alloc(), *dst = NULL;
    AVBufferRef buf = {0};
    AVHWFramesContext hw = {0};
    buf.data = (unsigned char *)&hw;
    buf.size = sizeof(hw);
    src->hw_frames_ctx = &buf;
    src->format = AV_PIX_FMT_NVTEGRA;
    src->color_trc = AVCOL_TRC_SMPTE2084;
    src->colorspace = AVCOL_SPC_BT2020_NCL;
    hw.sw_format = AV_PIX_FMT_P010LE;
    Info info = {0};
    art_info(src, &info);
    assert(info.depth == 10 && info.nvtegra && info.transfer == 2084 && info.space == 2020);
    hw.sw_format = AV_PIX_FMT_NV12;
    art_info(src, &info);
    assert(info.depth == 8);
    // Metadata reads never take the codec mutex.
    assert(!codec_locked);

    listed[0] = AV_PIX_FMT_NV12;
    listed[1] = AV_PIX_FMT_YUV420P10LE;
    listed[2] = AV_PIX_FMT_P010LE;
    listed[3] = AV_PIX_FMT_NONE;
    reject = AV_PIX_FMT_NONE;
    assert(art_download(src, 1, &dst) == 0 && dst->format == AV_PIX_FMT_P010LE && calls == 1);
    assert(dst->color_trc == src->color_trc && dst->colorspace == src->colorspace);
    av_frame_free(&dst);
    assert(art_download(src, 0, &dst) == 0 && dst->format == AV_PIX_FMT_NV12 && calls == 2);
    av_frame_free(&dst);

    // Only unsupported format errors permit trying the next advertised layout.
    reject = AV_PIX_FMT_P010LE;
    failure = AVERROR(EINVAL);
    assert(art_download(src, 1, &dst) == 0 && dst->format == AV_PIX_FMT_YUV420P10LE && calls == 4);
    av_frame_free(&dst);
    failure = AVERROR(ENOMEM);
    assert(art_download(src, 1, &dst) == failure && !dst && calls == 5);
    listed[1] = AV_PIX_FMT_NONE;
    assert(art_download(src, 1, &dst) == 0 && dst->format == AV_PIX_FMT_NV12 && calls == 6);
    av_frame_free(&dst);
    listed[0] = AV_PIX_FMT_RGBA;
    assert(art_download(src, 1, &dst) == AVERROR(ENOSYS) && !dst && calls == 6);
    // Every download path releases the codec mutex exactly once.
    assert(!codec_locked);
    src->hw_frames_ctx = NULL;
    av_frame_free(&src);
    return 0;
}
