// Windows fixture for the Switch decoder shim. Real threads, AVFrame and
// AVBufferRef ownership. Only the hardware send and GPU work are simulated.
#define ARTEMIS_TEST_THREADS
#include <switch/kernel/mutex.h>
#include <libavcodec/avcodec.h>
#include <stdio.h>
#include <stdlib.h>

#ifdef NDEBUG
#error Run the ownership fixture with assertions enabled
#endif

static HANDLE request, in_send, resume, finished, timer;
static int send_result, delay_us;
static bool shutdown_worker, drain;
static LONG callbacks;
static DWORD owner;
static LARGE_INTEGER send_end, worker_end;

static void wait_for(HANDLE event) {
    assert(WaitForSingleObject(event, 5000) == WAIT_OBJECT_0);
}

static int fake_send(AVCodecContext *ctx, const AVPacket *pkt) {
    assert(!ctx && codec_locked && (pkt == NULL) == drain);
    assert(SetEvent(in_send));
    wait_for(resume);
    if (delay_us) {
        LARGE_INTEGER due;
        due.QuadPart = -10LL * delay_us;
        assert(SetWaitableTimer(timer, &due, 0, NULL, NULL, FALSE));
        wait_for(timer);
    }
    QueryPerformanceCounter(&send_end);
    return send_result;
}

#define avcodec_send_packet fake_send
#include "../native/decoder.c"
#undef avcodec_send_packet

static DWORD WINAPI decode(void *arg) {
    Decoder *d = arg;
    const uint8_t byte = 0;
    for (;;) {
        wait_for(request);
        if (shutdown_worker) return 0;
        int result = art_send(d, drain ? NULL : &byte, 1, 0);
        QueryPerformanceCounter(&worker_end);
        assert(result == (send_result == AVERROR(EAGAIN) ? 1 : send_result));
        assert(!codec_locked && !atomic_load(&retired_frame) && !atomic_load(&retired_buffer));
        assert(SetEvent(finished));
    }
}

static void begin(int result, int delay) {
    send_result = result;
    delay_us = delay;
    assert(SetEvent(request));
    wait_for(in_send);
}

static void destroyed(void *opaque, uint8_t *data) {
    assert(!opaque && codec_locked);
    owner = GetCurrentThreadId();
    InterlockedIncrement(&callbacks);
    av_free(data);
}

static AVBufferRef *payload(void) {
    AVBufferRef *b = av_buffer_create(av_malloc(1), 1, destroyed, NULL, 0);
    assert(b && b->data);
    return b;
}

static AVFrame *picture(void) {
    AVFrame *f = av_frame_alloc();
    assert(f);
    f->format = AV_PIX_FMT_NVTEGRA;
    f->buf[0] = payload();
    return f;
}

static void retire(AVBufferRef **b, AVFrame **f) {
    art_retire_buffer(b);
    art_frame_free(f);
    assert(!*b && !*f);
}

static void ownership(Decoder *d, DWORD worker) {
    // A software fallback must not accept a previous generation's references.
    d->requested = AV_PIX_FMT_NONE;
    begin(0, 0);
    assert(!atomic_load(&retired_frame) && !atomic_load(&retired_buffer));
    assert(SetEvent(resume));
    wait_for(finished);
    d->requested = AV_PIX_FMT_NVTEGRA;

    const int codes[] = {0, AVERROR(EAGAIN), AVERROR(EIO), AVERROR_EOF};
    for (unsigned i = 0; i < sizeof(codes) / sizeof(*codes); ++i) {
        AVBufferRef *b = payload();
        AVFrame *f = picture();
        LONG before = callbacks;
        drain = codes[i] == AVERROR_EOF;
        begin(codes[i], 0);
        retire(&b, &f);
        assert(callbacks == before);
        assert(SetEvent(resume));
        wait_for(finished);
        assert(callbacks == before + 2 && owner == worker);
    }
    drain = false;
    // The second pair must fall back, not replace an already owned reference.
    AVBufferRef *a = payload(), *b = payload();
    AVFrame *first = picture(), *second = picture();
    LONG before = callbacks;
    begin(0, 0);
    retire(&a, &first);
    assert(!offer_release(&retired_buffer, b) && !offer_release(&retired_frame, second));
    assert(SetEvent(resume));
    retire(&b, &second);
    wait_for(finished);
    assert(callbacks == before + 4 && owner == GetCurrentThreadId());

    // Race publication against the last drain. Either owner may win.
    for (int i = 0; i < 10000; ++i) {
        AVFrame *frame = picture();
        AVBufferRef *ref = av_buffer_ref(frame->buf[0]);
        assert(ref);
        before = callbacks;
        begin(0, 0);
        assert(SetEvent(resume));
        if (i % 2) SwitchToThread();
        retire(&ref, &frame);
        wait_for(finished);
        assert(callbacks == before + 1);
    }
    puts("Ownership, saturation, error exits and 10000 close races passed");
}

static int order(const void *a, const void *b) {
    LONGLONG x = *(const LONGLONG *)a, y = *(const LONGLONG *)b;
    return (x > y) - (x < y);
}

static void measure(Decoder *d, int delay) {
    enum { N = 500 };
    LARGE_INTEGER frequency, start, end;
    LONGLONG cost[2][N], total[2] = {0}, tail[2][N], work[2] = {0};
    assert(QueryPerformanceFrequency(&frequency));
    for (int i = 0; i < N * 2; ++i) {
        int handoff = i % 2;
        AVFrame *frame = picture();
        AVBufferRef *ref = payload();
        LONG before = callbacks;
        // fake_send has identical timing in either mode. Disable the slot
        // operations on the control worker as well as on the control caller.
        d->requested = handoff ? AV_PIX_FMT_NVTEGRA : AV_PIX_FMT_NONE;
        if (delay) begin(0, delay);
        QueryPerformanceCounter(&start);
        if (delay) assert(SetEvent(resume));
        if (handoff) {
            retire(&ref, &frame);
        } else {
            // Original synchronous release sequence.
            art_buffer_unref(&ref);
            codec_lock();
            av_frame_free(&frame);
            codec_unlock();
        }
        QueryPerformanceCounter(&end);
        if (delay) wait_for(finished);
        assert(!ref && !frame && callbacks == before + 2);
        cost[handoff][i / 2] = end.QuadPart - start.QuadPart;
        total[handoff] += cost[handoff][i / 2];
        if (delay) {
            tail[handoff][i / 2] = worker_end.QuadPart - send_end.QuadPart;
            work[handoff] += tail[handoff][i / 2];
        }
    }
    double us = 1e6 / frequency.QuadPart;
    for (int i = 0; i < 2; ++i) {
        qsort(cost[i], N, sizeof(LONGLONG), order);
        printf("%s, injected %d us, n=%d, caller mean/p99 %.3f/%.3f us",
               i ? "handoff" : "sync", delay, N, total[i] * us / N, cost[i][494] * us);
        if (delay) {
            qsort(tail[i], N, sizeof(LONGLONG), order);
            printf(", worker tail %.3f/%.3f us", work[i] * us / N, tail[i][494] * us);
        }
        puts("");
    }
}

int main(void) {
    request = CreateEvent(NULL, FALSE, FALSE, NULL);
    in_send = CreateEvent(NULL, FALSE, FALSE, NULL);
    resume = CreateEvent(NULL, FALSE, FALSE, NULL);
    finished = CreateEvent(NULL, FALSE, FALSE, NULL);
    timer = CreateWaitableTimerExW(NULL, NULL, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS);
    Decoder *d = av_mallocz(sizeof(*d));
    assert(request && in_send && resume && finished && timer && d);
    d->packet = av_packet_alloc();
    DWORD worker;
    HANDLE thread = CreateThread(NULL, 0, decode, d, 0, &worker);
    assert(thread && d->packet);
    ownership(d, worker);
    measure(d, 0);
    measure(d, 2800);
    // A separately retained surface must stay alive past decoder teardown.
    AVFrame *frame = picture();
    AVBufferRef *held = av_buffer_ref(frame->buf[0]);
    assert(held);
    LONG before = callbacks;
    d->requested = AV_PIX_FMT_NVTEGRA;
    begin(0, 0);
    art_frame_free(&frame);
    assert(SetEvent(resume));
    wait_for(finished);
    shutdown_worker = true;
    assert(SetEvent(request));
    wait_for(thread);
    art_decoder_free(d);
    assert(callbacks == before);
    art_retire_buffer(&held);
    assert(!held && callbacks == before + 1 && owner == GetCurrentThreadId());
    CloseHandle(thread);
    CloseHandle(timer);
    CloseHandle(finished);
    CloseHandle(resume);
    CloseHandle(in_send);
    CloseHandle(request);
    return 0;
}
