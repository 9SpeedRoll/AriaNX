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
#include "gpu_trace.h"
#include "coverage.h"

enum { DkResult_Success = 0, REPORTS = 5 };
typedef uint64_t Counter;
typedef struct {
    struct { struct { void *handle; } memory; } post[1];
    bool pending, cmd;
    void *layer, *source;
    AVBufferRef *held;
    uint8_t *fence;
    unsigned reports_offset;
    GpuRow trace;
    FENCE_OWNER_FIELD
} Submission;
typedef struct {
    int queue, swapchain, acquired, shown;
    unsigned images;
    unsigned last;
    bool in_place, seeded;
    uint64_t in_place_writes;
    bool overlap_unavailable;
    bool deferred_wait;
    unsigned image_fence;
    Submission slots[2], *work;
    struct { uint64_t acquire_ns, fence_ns; } timings;
    GpuTrace trace;
} Video;

static _Atomic unsigned gpu_wait;
static bool error, fail_after, timeout, fail_slot;
static int image;
static unsigned ticks, acquisitions, waits, allocated, released, collected, image_waits;
static uint64_t armGetSystemTick(void) { return ++ticks; }
static uint64_t armTicksToNs(uint64_t t) { return t; }
static bool dkQueueIsInErrorState(int q) { (void)q; return error; }
static int dkQueueAcquireImage(int q, int chain) {
    (void)q; (void)chain;
    assert(atomic_load(&gpu_wait) == 2 && !codec_locked);
    ++acquisitions;
    return image;
}
static void dkSwapchainAcquireImage(int chain, int *slot, unsigned *fence) {
    *slot = dkQueueAcquireImage(0, chain);
    *fence = acquisitions;
}
static void dkQueueWaitFence(int q, unsigned *fence) {
    (void)q;
    assert(*fence == acquisitions && !codec_locked && !atomic_load(&gpu_wait));
    ++image_waits;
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
    if (s->trace.kind == 1 && s->trace.id) {
        s->trace.gpu_start = 10000;
        s->trace.gpu_end = 12000;
    }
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
    v->images = 2;
}

#if ARTEMIS_FENCE_CHECKS
#define EXPECT_FAULT(code, action) do { \
    expected_fault = code; \
    if (!setjmp(caught)) { action; assert(0); } \
    assert(expected_fault == 0); \
} while (0)

static void incorrect_ownership(void) {
    Video v = {.images = 2};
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
    Video v = {.images = 2};
    submit(&v, 0);
    v.slots[0].post[0].memory.handle = &v;
    Submission *s = &v.slots[0];
    AVBufferRef *pin = s->held;
    for (int fault = 0; fault < 4; ++fault) {
        image = fault == 0 ? -1 : 1;
        error = fault == 1;
        timeout = fault == 2;
        fail_after = fault == 3;
        assert(!ar_video_prepare(&v, fault < 2, true));
        assert(!atomic_load(&gpu_wait) && !codec_locked && !released && !collected);
        assert(s->pending && s->held == pin && s->layer == pin->data && s->source == pin->data);
    }
    assert(acquisitions == 1 && waits == 2 && v.acquired == -1);
    // Simulated recovery. The production client exits on a failed prepare.
    error = fail_after = false;
    assert(ar_video_prepare(&v, false, true) && !s->pending);
    assert(!s->layer && !s->source && !s->held && collected == 1 && released == 1);
    assert(acquisitions == 2 && waits == 3);
}

static void delayed_release(void) {
    Video v = {.images = 2};
    v.slots[0].post[0].memory.handle = &v;
    submit(&v, 0);
    AVBufferRef *retained = av_buffer_ref(v.slots[0].held);
    assert(retained);
    submit(&v, 1);
    // Only the older slot retires into the worker mailbox.
    atomic_store(&retired_buffer, &open_slot);
    assert(ar_video_prepare(&v, true, true));
    assert(v.work == &v.slots[0] && av_buffer_get_ref_count(retained) == 2);
    submit(&v, 0);
    AVBufferRef *worker = close_release(&retired_buffer);
    assert(worker && worker->data == retained->data);
    art_buffer_unref(&worker);
    assert(*v.slots[0].fence && !*retained->data);
    art_buffer_unref(&retained);
    assert(allocated == released + 2 && retire(&v) && allocated == released);
}

static void immediate_reservation(void) {
    Video v = {.acquired = -1, .images = 3};
    const unsigned before = acquisitions, completed = waits;
    assert(ar_video_reserve_next_image(&v) == -2); // no successful Present
    submit(&v, 0);
    submit(&v, 1);
    v.work = &v.slots[1];
    assert(ar_video_reserve_next_image(&v) == -2); // double buffered
    v.images = 3;
    error = true;
    assert(ar_video_reserve_next_image(&v) == -1 && acquisitions == before);
    error = false;
    image = -1;
    assert(ar_video_reserve_next_image(&v) == -1 && !v.deferred_wait);
    image = 2;
    gpu_trace_submit(&v.trace, &v.work->trace, (TraceTag){0}, 1, 0, 0, 0, 0, ticks);
    assert(ar_video_reserve_next_image(&v) == 2 && v.deferred_wait);
    assert(ar_video_reservation_delay_ns(&v) == 1);
    assert(!prepared_for_submission(&v) && waits == completed && !image_waits);
    assert(v.slots[0].held && v.slots[1].held && !atomic_load(&gpu_wait));
    assert(ar_video_reserve_next_image(&v) == -2 && acquisitions == before + 2);
    const uint64_t acquired = v.trace.acquired_at;
    timeout = true;
    assert(!ar_video_prepare(&v, true, false) && !prepared_for_submission(&v));
    assert(v.slots[0].held && v.slots[1].held && !image_waits);
    // Simulate late retirement and one interrupted selection. The same
    // image stays reserved through both preparations and waits exactly once.
    timeout = false;
    assert(ar_video_prepare(&v, true, false) && prepared_for_submission(&v));
    assert(ar_video_prepare(&v, true, false) && !image_waits);
    assert(!v.slots[0].held && v.slots[1].held && v.work == &v.slots[0]);
    assert(acquisitions == before + 2 && v.trace.acquired_at == acquired && v.trace.reuses == 2);
    wait_reserved_image(&v);
    wait_reserved_image(&v);
    assert(image_waits == 1 && !v.deferred_wait);
    submit(&v, 0);
    v.images = 3;
    v.work = &v.slots[0];
    assert(ar_video_reserve_next_image(&v) == 2 && !prepared_for_submission(&v));
    // Disconnect before any draw. No extra wait is queued during retirement.
    assert(retire(&v) && image_waits == 1 && allocated == released);
    puts("early reservation, two pending slots, timeout, reuse and disconnect OK");
}

static void drain_trace(void) {
    Video v = {.images = 2};
    fail_slot = false;
    v.acquired = -1;
    image = 0;
    assert(ar_video_prepare(&v, true, false));
    const uint64_t first = v.trace.acquired_at;
    // The skipped selection holds its image until the next prepare.
    assert(ar_video_prepare(&v, true, false));
    assert(v.trace.acquired_at == first && v.trace.reuses == 1);
    submit(&v, 1);
    gpu_trace_submit(&v.trace, &v.slots[1].trace, (TraceTag){51, 1}, 1, image,
                     first + 2, first + 3, first + 4, first + 5);
    ticks += 6;
    image = 1;
    assert(ar_video_prepare(&v, true, false));
    assert(v.trace.reuses == 0 && v.trace.acquired_at > first);
    submit(&v, 0);
    gpu_trace_submit(&v.trace, &v.slots[0].trace, (TraceTag){51, 3}, 0, image,
                     first + 9, first + 10, first + 11, first + 12);
    ticks += 6;
    GpuRow row;
    timeout = true;
    assert(!retire(&v) && !gpu_trace_pop(&v.trace, &row));
    timeout = false;
    assert(retire(&v) && retire(&v));
    assert(gpu_trace_pop(&v.trace, &row));
    assert(row.id == 1 && row.frame == 51 && row.kind == 1);
    assert(row.cmd_slot == 1 && row.image_slot == 0 && row.prepare_reuses == 1);
    assert(row.acquire_start == (int64_t)first && row.acquire_end == row.acquire_start + 1);
    assert(row.gpu_start == 10000 && row.gpu_end == 12000);
    assert(row.fence_start > row.present_end && row.fence_end == row.fence_start + 1);
    assert(gpu_trace_pop(&v.trace, &row));
    assert(row.id == 2 && row.frame == 51 && row.kind == 3);
    assert(row.cmd_slot == 0 && row.image_slot == 1 && row.prepare_reuses == 0);
    assert(!row.gpu_start && !row.gpu_end && !row.dropped);
    assert(!gpu_trace_pop(&v.trace, &row));
    // No event from an untagged slot reuse, even after a tagged draw.
    submit(&v, 1);
    assert(retire(&v) && !gpu_trace_pop(&v.trace, &row));
    assert(allocated == released && released == collected);
    GpuRow work = {0};
    for (int i = 0; i < GPU_TRACE_CAPACITY + 1; ++i) {
        gpu_trace_submit(&v.trace, &work, (TraceTag){52 + i, 2}, 0, 0, 1, 2, 3, 4);
        gpu_trace_retired(&v.trace, &work, 5, 6);
    }
    assert(gpu_trace_pop(&v.trace, &row) && row.frame == 53 && row.dropped == 1);
    // Starting another capture drops the FIFO and disarms old submissions
    // without touching their live fences or the next draw's reserved image.
    for (unsigned i = 0; i < 2; ++i) {
        submit(&v, i);
        gpu_trace_submit(&v.trace, &v.slots[i].trace, (TraceTag){71 + i, 1}, i, i, 1, 2, 3, 4);
    }
    v.trace.last_calibration = ticks;
    unsigned before = waits;
    ar_video_begin_gpu_trace(&v);
    assert(waits == before && *v.slots[0].fence && *v.slots[1].fence);
    assert(!v.trace.last_calibration && !gpu_trace_pop(&v.trace, &row));
    assert(retire(&v) && !gpu_trace_pop(&v.trace, &row));
    assert(ar_video_prepare(&v, true, false) && ar_video_prepare(&v, true, false));
    const uint64_t reserved = v.trace.acquired_at;
    before = acquisitions;
    ar_video_begin_gpu_trace(&v);
    assert(ar_video_prepare(&v, true, false) && acquisitions == before);
    submit(&v, 0);
    gpu_trace_submit(&v.trace, &v.slots[0].trace, (TraceTag){73, 1}, 0, image, 1, 2, 3, 4);
    assert(retire(&v) && gpu_trace_pop(&v.trace, &row));
    assert(row.id == 1 && row.frame == 73 && !row.dropped && row.prepare_reuses == 2);
    assert(row.acquire_start == (int64_t)reserved && row.acquire_end == row.acquire_start + 1);
    assert(allocated == released && released == collected);
    puts("trace owner, held image, fresh/refill, timeout, reuse, overflow and restart OK");
}

static void coverage_test(void) {
    assert(clear_pass(false, false) && clear_pass(false, true));
    assert(clear_pass(true, false) && !clear_pass(true, true));
    const VideoCoverage fit = {{0, 60.25f, 1280, 599.5f}, {0, 60, 1280, 600}};
    const float full[] = {0, 0, 1280, 720};
    const uint32_t clip[] = {0, 0, 1280, 720};
    assert(same_coverage(&fit, fit.viewport, fit.scissor));
    assert(!same_coverage(&fit, full, fit.scissor));
    assert(!same_coverage(&fit, fit.viewport, clip));
    assert(video_covers_overlay(full, clip, 0, 0, 1280, 720));
    assert(video_covers_overlay(fit.viewport, fit.scissor, 0, 61, 1280, 598));
    assert(!video_covers_overlay(fit.viewport, fit.scissor, 0, 60, 1280, 599));
    assert(!video_covers_overlay(fit.viewport, fit.scissor, 0, 61, 1280, 599));
    assert(!video_covers_overlay(full, fit.scissor, 0, 0, 1280, 720));
    assert(!video_covers_overlay(full, clip, 1, 1, UINT32_MAX, 1));
}

static void in_place_test(void) {
    for (unsigned count = 2; count <= 3; ++count) {
        Video v = {.images = count, .acquired = -1, .shown = -1};
        v.slots[0].cmd = true;
        unsigned before = acquisitions;
        image = 1;
        assert(ar_video_in_place(&v, true) == 0);
        assert(!can_update(&v));
        assert(ar_video_prepare(&v, true, false) && acquisitions == before + 1);
        finish_target(&v, 1, true, false);
        assert(can_update(&v));
        for (int i = 0; i < 500; i++) {
            submit(&v, v.work == &v.slots[1]);
            v.images = count;
            assert(ar_video_prepare(&v, true, false));
            assert(prepared_for_submission(&v) && v.acquired == -1);
            assert(ar_video_reserve_next_image(&v) == -2);
            finish_target(&v, 1, true, true);
        }
        assert(acquisitions == before + 1);
        assert(ar_video_in_place(&v, false) == 500 && !can_update(&v));
        assert(ar_video_prepare(&v, true, false) && acquisitions == before + 2);
        ar_video_in_place(&v, true);
        assert(!can_update(&v));
        finish_target(&v, 1, false, false);
        assert(!can_update(&v));
        assert(retire(&v) && allocated == released);
    }
    image = 0;
}

int main(void) {
    failures();
#if ARTEMIS_FENCE_CHECKS
    incorrect_ownership();
#endif
    delayed_release();
    coverage_test();
    in_place_test();
    // Smooth and mixed rates may only retire, even if a draw will be held.
    Video paced = {.images = 2};
    submit(&paced, 0);
    unsigned before = acquisitions;
    assert(!ar_video_pending_post(&paced) && ar_video_retire_post(&paced));
    assert(paced.slots[0].pending);
    paced.slots[0].post[0].memory.handle = &paced;
    assert(!ar_video_pending_post(&paced));
    submit(&paced, 1);
    assert(ar_video_pending_post(&paced));
    timeout = true;
    assert(!ar_video_retire_post(&paced) && paced.slots[0].held);
    timeout = false;
    assert(ar_video_retire_post(&paced) && !ar_video_pending_post(&paced));
    assert(ar_video_retire_post(&paced) && !paced.work && paced.acquired == -1);
    assert(before == acquisitions && paced.slots[1].pending && retire(&paced) && allocated == released);
    for (unsigned mode = 0; mode < 5; ++mode) {
        Video v = {.images = 2};
        bool overlap = mode != 3, early = mode != 0;
        fail_slot = mode == 4;
        if (mode != 2) v.slots[0].post[0].memory.handle = &v;
        submit(&v, 0);
        assert(ar_video_prepare(&v, overlap, early));
        assert(v.slots[0].pending == (overlap && !fail_slot));
        assert(v.overlap_unavailable == fail_slot);
        assert(v.work == &v.slots[overlap && !fail_slot]);
        assert(retire(&v) && allocated == released);
    }
    Video v = {.images = 2};
    submit(&v, 0);
    submit(&v, 1);
    v.slots[0].post[0].memory.handle = &v;
    v.slots[1].post[0].memory.handle = &v.slots[1];
    for (unsigned i = 0; i < 10000; ++i) {
        Submission *last = &v.slots[v.last];
        AVBufferRef *retained = av_buffer_ref(v.slots[1 - v.last].held);
        assert(retained && av_buffer_get_ref_count(retained) == 2);
        if (i % 2) atomic_store(&retired_buffer, &open_slot);
        unsigned before = acquisitions;
        assert(ar_video_prepare(&v, true, true));
        assert(last->held && last->pending && *last->fence && !v.work->pending && v.work != last);
        unsigned completed = waits;
        // A stale draw or interrupted selection can prepare the same image
        // again. The final submit-time check must also be idempotent.
        assert(ar_video_prepare(&v, true, true) && last->pending);
        assert(acquisitions == before + 1 && waits == completed);
        AVBufferRef *worker = close_release(&retired_buffer);
        assert((worker != NULL) == (i % 2 != 0));
        if (worker) art_buffer_unref(&worker);
        assert(av_buffer_get_ref_count(retained) == 1 && allocated == released + 2);
        art_buffer_unref(&retained);
        assert(allocated == released + 1 && released == collected);
        submit(&v, 1 - v.last);
    }
    assert(retire(&v) && allocated == released && released == collected);
    drain_trace();
    immediate_reservation();
    printf("retired %u buffers exactly once\n", released);
    return 0;
}
