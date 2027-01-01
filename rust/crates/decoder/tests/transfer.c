// Standalone desktop test of the Switch shim. Script receive outcomes and
// hardware transfers. Frame allocation, metadata and ownership use FFmpeg.
#include <assert.h>
#include <errno.h>
#include <stdio.h>
#include <libavcodec/avcodec.h>
#include <libavutil/hwcontext.h>
#include <libavutil/mem.h>
#include <switch/kernel/mutex.h>

static enum AVPixelFormat listed[4], reject;
static int failure, calls;

static unsigned allocated, freed, released;
static int result;

static AVFrame *counted_alloc(void) {
    AVFrame *frame = av_frame_alloc();
    if (frame) ++allocated;
    return frame;
}

static void counted_free(AVFrame **frame) {
    assert(codec_locked);
    if (*frame) ++freed;
    av_frame_free(frame);
}

static void release_payload(void *opaque, uint8_t *bytes) {
    (void)opaque;
    assert(codec_locked);
    ++released;
    av_free(bytes);
}

static int test_receive(AVCodecContext *ctx, AVFrame *frame) {
    assert(codec_locked);
    if (ctx) return avcodec_receive_frame(ctx, frame);
    // Also leave partial output on failure to catch stale refs in the spare.
    assert(!frame->buf[0] && !frame->data[0] && frame->pts == AV_NOPTS_VALUE);
    frame->buf[0] = av_buffer_create(av_malloc(1), 1, release_payload, NULL, 0);
    assert(frame->buf[0] && frame->buf[0]->data);
    frame->data[0] = frame->buf[0]->data;
    frame->pts = 42;
    return result;
}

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
#define avcodec_receive_frame test_receive
#define av_frame_alloc counted_alloc
#define av_frame_free counted_free
#include "../native/decoder.c"
#undef av_frame_free
#undef av_frame_alloc
#undef avcodec_receive_frame

static void test_tail(void) {
    enum { count = 1000 };
    Decoder *d = av_mallocz(sizeof(*d));
    AVFrame *held = NULL, *out = NULL;
    assert(d);
    for (int i = 0; i < count; ++i) {
        result = 0;
        assert(art_receive(d, &out) == 1 && out && out != held);
        if (i == 0) {
            held = out;
            held->data[0][0] = 77;
            out = NULL;
        } else {
            art_frame_free(&out);
        }
        result = AVERROR(EAGAIN);
        assert(art_receive(d, &out) == 0 && !out);
        assert(released == 2u * (i + 1) - 1);
    }
    assert(allocated == count + 1 && freed == count - 1);
    assert(codec_locks == 3 * count - 1 && !codec_locked);
    printf("%d pictures and trailing EAGAIN, %u allocations, %u frees, %u locks before teardown\n",
           count, allocated, freed, codec_locks);
    result = AVERROR_EOF;
    assert(art_receive(d, &out) == 0 && !out);
    result = AVERROR(EIO);
    assert(art_receive(d, &out) == result && !out);
    assert(allocated == count + 1 && released == 2 * count + 1);
    art_decoder_free(d);
    assert(!codec_locked && freed == count && held->pts == 42 && held->data[0][0] == 77);
    art_frame_free(&held);
    assert(!held && !codec_locked && freed == allocated && released == 2 * count + 2);
}

// Pass tests/data/red.hevc to also exercise the real desktop HEVC decoder
// with the Switch frame ownership and cleanup path.
static void test_hevc(const char *path) {
    uint8_t bytes[4096];
    FILE *input = fopen(path, "rb");
    assert(input);
    size_t n = fread(bytes, 1, sizeof(bytes), input);
    assert(n && n < sizeof(bytes) && feof(input));
    fclose(input);
    int slice = 0;
    const AVCodec *codec = art_codec(0x200, &slice);
    const Options options = {64, 48, 60, 1, 0, 1, 0, 0, 0};
    Decoder *d = NULL;
    assert(codec && art_decoder_open(&d, codec, &options, NULL, NULL) == 0);
    AVFrame *held[2] = {0};
    for (int i = 0; i < 2; ++i) {
        if (i) art_flush(d);
        assert(art_send(d, bytes, (int)n, 100 + i) == 0);
        AVFrame *out = NULL;
        assert(art_receive(d, &held[i]) >= 0);
        if (held[i]) assert(art_receive(d, &out) == 0 && !out);
        assert(art_send(d, NULL, 0, 0) == 0);
        if (!held[i]) assert(art_receive(d, &held[i]) == 1);
        assert(art_receive(d, &out) == 0 && !out);
    }
    art_decoder_free(d);
    assert(held[0] != held[1]);
    for (int i = 0; i < 2; ++i) {
        AVFrame *f = held[i];
        assert(f->pts == 100 + i && f->width == 64 && f->height == 48);
        assert(f->format == AV_PIX_FMT_YUV420P10LE && f->data[0]);
        assert(((uint16_t *)f->data[0])[0] >> 2 == 81);
        art_frame_free(&held[i]);
    }
    assert(!codec_locked && freed == allocated);
    puts("HEVC drain, reset and retained frames passed");
}

int main(int argc, char **argv) {
    test_tail();
    if (argc == 2) test_hevc(argv[1]);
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
