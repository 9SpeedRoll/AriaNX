// Shared by the Switch renderer and the Windows fence/ownership fixture.
void ar_video_begin_gpu_trace(Video *v) {
    // A capture can start with both slots still in flight, or with an image
    // already reserved. Only forget the old trace, never retire work here.
    for (unsigned i = 0; i < sizeof(v->slots) / sizeof(v->slots[0]); ++i)
        v->slots[i].trace.id = 0;
    v->trace.head = v->trace.count = 0;
    v->trace.serial = v->trace.dropped = v->trace.last_calibration = 0;
}

static bool retire_slot(Video *v, Submission *s) {
    VERIFY_OWNER(s);
    if (dkQueueIsInErrorState(v->queue)) return false;
    if (s->pending) {
        const uint64_t start = armGetSystemTick();
        atomic_store_explicit(&gpu_wait, 1, memory_order_relaxed);
        bool done = dkFenceWait(&s->fence, 1000000000LL) == DkResult_Success;
        atomic_store_explicit(&gpu_wait, 0, memory_order_relaxed);
        if (!done) return false;
        const uint64_t end = armGetSystemTick();
        v->timings.fence_ns += armTicksToNs(end - start);
        if (dkQueueIsInErrorState(v->queue)) return false;
        VERIFY_OWNER(s);
        collect_counters(v, s);
        gpu_trace_retired(&v->trace, &s->trace, start, end);
        FORGET_OWNER(s);
        s->pending = false;
        s->layer = NULL;
        s->source = NULL;
        trace_line("retire_slot freeing held v=%p held=%p", v, s->held);
        art_retire_buffer(&s->held);
        VERIFY_OWNER(s);
        trace_line("retire_slot held retired v=%p", v);
    }
    return true;
}

static bool retire(Video *v) {
    return retire_slot(v, &v->slots[1 - v->last]) && retire_slot(v, &v->slots[v->last]);
}

bool ar_video_pending_post(const Video *v) {
    const Submission *next = &v->slots[1 - v->last];
    return next->pending && next->post[0].memory.handle;
}

// Smooth can hold a queued frame. Finish only the next slot for reuse,
// without acquiring a swapchain image or changing the next command slot.
bool ar_video_retire_post(Video *v) {
    return !ar_video_pending_post(v) || retire_slot(v, &v->slots[1 - v->last]);
}

// Experimental. Copying a finished frame
// into the displayed image can still tear during scanout, including the HUD.
// Never pretend the displayed image was dequeued. A real reservation and
// its release fence always take precedence, even across mode changes.
uint64_t ar_video_in_place(Video *v, bool enable) {
    v->in_place = enable;
    if (!enable) v->seeded = false;
    return v->in_place_writes;
}

static bool can_update(const Video *v) {
    return v->in_place && v->seeded && (unsigned)v->shown < v->images &&
           v->acquired < 0 && !v->deferred_wait;
}

static void finish_target(Video *v, int slot, bool reusable, bool updated) {
    v->acquired = -1;
    v->shown = slot;
    v->seeded = reusable && v->in_place;
    if (updated) ++v->in_place_writes;
}

static bool acquire(Video *v, bool defer_wait) {
    if (v->acquired >= 0) return true;
    const uint64_t start = armGetSystemTick();
    atomic_store_explicit(&gpu_wait, 2, memory_order_relaxed);
    int slot = -1;
    if (defer_wait) dkSwapchainAcquireImage(v->swapchain, &slot, &v->image_fence);
    else slot = dkQueueAcquireImage(v->queue, v->swapchain);
    atomic_store_explicit(&gpu_wait, 0, memory_order_relaxed);
    const uint64_t end = armGetSystemTick();
    v->timings.acquire_ns = armTicksToNs(end - start);
    if ((unsigned)slot >= v->images) return false;
    v->trace.acquired_at = start;
    v->trace.acquired_until = end;
    v->trace.reuses = 0;
    v->acquired = slot;
    v->deferred_wait = defer_wait;
    return true;
}

// Dequeue immediately after Present with both command slots
// still in flight. Keep the release fence off the queue until an actual draw
// so stopping the stream here leaves no additional GPU wait at teardown.
int ar_video_reserve_next_image(Video *v) {
    // -2 means no dequeue was attempted. Only an actual device or dequeue
    // error (-1) must quarantine the renderer.
    if (dkQueueIsInErrorState(v->queue)) return -1;
    if (v->in_place || v->images != 3 || v->acquired >= 0 || !v->slots[v->last].pending) return -2;
    return acquire(v, true) ? v->acquired : -1;
}

// Already recorded by Present and acquire, even without the trace picker.
uint64_t ar_video_reservation_delay_ns(const Video *v) {
    return armTicksToNs(v->trace.acquired_at - v->trace.last_present);
}

// An early reservation leaves work pointing at the last submitted command
// slot. An unprepared draw must still retire it before touching its storage.
static bool prepared_for_submission(const Video *v) {
    return (v->acquired >= 0 || can_update(v)) && !v->work->pending;
}

static void wait_reserved_image(Video *v) {
    if (v->deferred_wait) {
        dkQueueWaitFence(v->queue, &v->image_fence);
        v->deferred_wait = false;
    }
}

// Reserve only for an eligible picture. An interrupted draw keeps the same
// image until the next submission, including any software fallback.
bool ar_video_prepare(Video *v, bool overlap, bool early_post) {
    overlap = overlap && !v->overlap_unavailable;
    if (overlap && !v->slots[1].cmd) {
        uint32_t reports = v->slots[0].reports_offset + REPORTS * sizeof(Counter);
        overlap = create_slot(v, &v->slots[1], reports);
        v->overlap_unavailable = !overlap;
    }
    v->work = &v->slots[overlap ? 1 - v->last : 0];
    if (overlap ? !retire_slot(v, v->work) : !retire(v)) return false;
    // The final idempotent acquire in submit() is not an extra preparation.
    if (v->acquired >= 0) v->trace.reuses++;
    // Only the selected slot needs to finish, including filtered draws.
    (void)early_post;
    return can_update(v) || acquire(v, false);
}
