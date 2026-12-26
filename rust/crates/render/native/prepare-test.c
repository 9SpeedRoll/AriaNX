// Windows fixture. Use the decoder's FFmpeg 7 test SDK and mutex stand-in.
// Fence and swapchain results are injected. Retirement and reference counts
// use the same code as the Switch renderer and decoder.
#ifdef NDEBUG
#error This test requires assertions
#endif
#include <stdio.h>
#include "../../decoder/native/decoder.c"
#if ARTEMIS_FENCE_CHECKS
#include <setjmp.h>
static jmp_buf caught;
static unsigned expected_fault;
static void ar_video_ownership_fault(unsigned reason, const void *object) {
    assert(expected_fault && reason == expected_fault && object);
    expected_fault = 0;
    longjmp(caught, 1);
}
#endif
#include "ownership.h"

enum { DkResult_Success = 0, REPORTS = 5 };
typedef uint64_t Counter;
typedef struct {
    bool pending, cmd;
    void *layer, *source;
    AVBufferRef *held;
    uint8_t *fence;
    unsigned reports_offset;
    FENCE_OWNER_FIELD
} Submission;
typedef struct {
    int queue, swapchain, acquired;
    unsigned last;
    bool overlap_unavailable;
    Submission slots[2], *work;
    struct { struct { void *handle; } memory; } post[1];
    struct { uint64_t acquire_ns, fence_ns; } timings;
} Video;

static _Atomic unsigned gpu_wait;
static bool error, fail_after, timeout, fail_slot;
static int image;
static unsigned ticks, acquisitions, waits, allocated, released, collected;
static uint64_t armGetSystemTick(void) { return ++ticks; }
static uint64_t armTicksToNs(uint64_t t) { return t; }
static bool dkQueueIsInErrorState(int q) { (void)q; return error; }
static int dkQueueAcquireImage(int q, int chain) {
    (void)q; (void)chain;
    assert(atomic_load(&gpu_wait) == 2 && !codec_locked);
    ++acquisitions;
    return image;
}
static int dkFenceWait(uint8_t **reading, int64_t ns) {
    assert(ns == 1000000000LL && !codec_locked && atomic_load(&gpu_wait) == 1);
    ++waits;
    if (timeout) return -1;
    error = fail_after;
    **reading = 0;
    return DkResult_Success;
}
static bool create_slot(Video *v, Submission *s, uint32_t offset) {
    assert(s == &v->slots[1] && !s->pending);
    s->reports_offset = offset;
    s->cmd = !fail_slot;
    return s->cmd;
}
static void collect_counters(Video *v, Submission *s) {
    (void)v;
    assert(s->pending && s->held && !*s->fence && !error);
    ++collected;
}
#define trace_line(...) ((void)0)
#include "prepare.h"

static void destroyed(void *opaque, uint8_t *data) {
    assert(codec_locked && !opaque && !*data);
    ++released;
    av_free(data);
}

static void submit(Video *v, unsigned i) {
    Submission *s = &v->slots[i];
    assert(!s->pending && !s->held);
    s->held = av_buffer_create(av_malloc(1), 1, destroyed, NULL, 0);
    assert(s->held && s->held->data);
    ++allocated;
    v->last = i;
    s->layer = s->source = s->fence = s->held->data;
    // Track each buffer separately, even across reuse of this command slot.
    *s->fence = 1;
    CAPTURE_OWNER(s);
    s->pending = s->cmd = true;
    v->acquired = -1;
}

#if ARTEMIS_FENCE_CHECKS
#define EXPECT_FAULT(code, action) do { \
    expected_fault = code; \
    if (!setjmp(caught)) { action; assert(0); } \
    assert(expected_fault == 0); \
} while (0)

static void incorrect_ownership(void) {
    Video v = {0};
    Submission *s = &v.slots[0];
    submit(&v, 0);
    unsigned before = released;
    EXPECT_FAULT(5, CAPTURE_OWNER(s));
    s->pending = false;
    EXPECT_FAULT(1, retire_slot(&v, s));
    s->pending = true;
    s->layer = NULL;
    EXPECT_FAULT(3, retire_slot(&v, s));
    s->layer = s->held->data;
    s->owner.data = NULL;
    EXPECT_FAULT(4, retire_slot(&v, s));
    s->owner.data = s->held->data;
    assert(released == before && *s->fence);
    assert(retire_slot(&v, s) && released == before + 1);
    s->source = &v;
    EXPECT_FAULT(2, retire_slot(&v, s));
    EXPECT_FAULT(6, CAPTURE_OWNER(s));
    s->source = NULL;
    // CPU and overlay-only submissions may have no decoder pin.
    s->layer = &v;
    CAPTURE_OWNER(s);
    s->pending = true;
    VERIFY_OWNER(s);
    puts("six ownership faults detected before reuse");
}
#endif

static void failures(void) {
    Video v = {0};
    submit(&v, 0);
    v.post[0].memory.handle = &v;
    Submission *s = &v.slots[0];
    AVBufferRef *pin = s->held;
    for (int fault = 0; fault < 4; ++fault) {
        image = fault == 0 ? -1 : 1;
        error = fault == 1;
        timeout = fault == 2;
        fail_after = fault == 3;
        assert(!ar_video_prepare(&v, true, true));
        assert(!atomic_load(&gpu_wait) && !codec_locked && !released && !collected);
        assert(s->pending && s->held == pin && s->layer == pin->data && s->source == pin->data);
    }
    assert(acquisitions == 2 && waits == 2 && v.acquired == 1);
    // Simulated recovery. The production client exits on a failed prepare.
    error = fail_after = false;
    assert(ar_video_prepare(&v, true, true) && !s->pending);
    assert(!s->layer && !s->source && !s->held && collected == 1 && released == 1);
    assert(acquisitions == 2 && waits == 3);
}

static void delayed_release(void) {
    Video v = {0};
    v.post[0].memory.handle = &v;
    submit(&v, 0);
    AVBufferRef *retained = av_buffer_ref(v.slots[0].held);
    assert(retained);
    submit(&v, 1);
    // Both slots retire. Only the older slot can enter the worker mailbox.
    atomic_store(&retired_buffer, &open_slot);
    assert(ar_video_prepare(&v, true, true));
    assert(v.work == &v.slots[0] && av_buffer_get_ref_count(retained) == 2);
    submit(&v, 0);
    AVBufferRef *worker = close_release(&retired_buffer);
    assert(worker && worker->data == retained->data);
    art_buffer_unref(&worker);
    assert(*v.slots[0].fence && !*retained->data);
    art_buffer_unref(&retained);
    assert(allocated == released + 1 && retire(&v) && allocated == released);
}

int main(void) {
    failures();
#if ARTEMIS_FENCE_CHECKS
    incorrect_ownership();
#endif
    delayed_release();
    // Smooth and mixed rates may only retire, even if a draw will be held.
    Video paced = {0};
    submit(&paced, 0);
    unsigned before = acquisitions;
    assert(!ar_video_pending_post(&paced) && ar_video_retire_post(&paced));
    assert(paced.slots[0].pending);
    paced.post[0].memory.handle = &paced;
    assert(ar_video_pending_post(&paced));
    timeout = true;
    assert(!ar_video_retire_post(&paced) && paced.slots[0].held);
    timeout = false;
    assert(ar_video_retire_post(&paced) && !ar_video_pending_post(&paced));
    assert(ar_video_retire_post(&paced) && !paced.work && paced.acquired == -1);
    assert(before == acquisitions && allocated == released);
    for (unsigned mode = 0; mode < 5; ++mode) {
        Video v = {0};
        bool overlap = mode != 3, early = mode != 0;
        fail_slot = mode == 4;
        if (mode != 2) v.post[0].memory.handle = &v;
        submit(&v, 0);
        assert(ar_video_prepare(&v, overlap, early));
        assert(v.slots[0].pending == (mode == 0 || mode == 2));
        assert(v.overlap_unavailable == fail_slot);
        assert(v.work == &v.slots[overlap && !fail_slot]);
        assert(retire(&v) && allocated == released);
    }
    Video v = {0};
    submit(&v, 0);
    submit(&v, 1);
    v.post[0].memory.handle = &v;
    for (unsigned i = 0; i < 10000; ++i) {
        Submission *last = &v.slots[v.last];
        AVBufferRef *retained = av_buffer_ref(last->held);
        assert(retained && av_buffer_get_ref_count(retained) == 2);
        if (i % 2) atomic_store(&retired_buffer, &open_slot);
        unsigned before = acquisitions;
        assert(ar_video_prepare(&v, true, true));
        assert(!last->held && !last->pending && !v.work->pending && v.work != last);
        unsigned completed = waits;
        // A stale draw or interrupted selection can prepare the same image
        // again. The final submit-time check must also be idempotent.
        assert(ar_video_prepare(&v, true, true) && retire(&v));
        assert(acquisitions == before + 1 && waits == completed);
        AVBufferRef *worker = close_release(&retired_buffer);
        assert((worker != NULL) == (i % 2 != 0));
        if (worker) art_buffer_unref(&worker);
        assert(av_buffer_get_ref_count(retained) == 1 && allocated == released + 1);
        art_buffer_unref(&retained);
        assert(allocated == released && released == collected);
        submit(&v, 1 - v.last);
    }
    assert(retire(&v) && allocated == released && released == collected);
    printf("retired %u buffers exactly once\n", released);
    return 0;
}
