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
    return v->post[0].memory.handle && v->slots[v->last].pending;
}

// Smooth can hold a queued frame. Finish only the previous shared work,
// without acquiring a swapchain image or changing the next command slot.
bool ar_video_retire_post(Video *v) {
    return !ar_video_pending_post(v) || retire(v);
}

static bool acquire(Video *v) {
    if (v->acquired >= 0) return true;
    const uint64_t start = armGetSystemTick();
    atomic_store_explicit(&gpu_wait, 2, memory_order_relaxed);
    int slot = dkQueueAcquireImage(v->queue, v->swapchain);
    atomic_store_explicit(&gpu_wait, 0, memory_order_relaxed);
    const uint64_t end = armGetSystemTick();
    v->timings.acquire_ns = armTicksToNs(end - start);
    if ((unsigned)slot >= v->images) return false;
    v->trace.acquired_at = start;
    v->trace.acquired_until = end;
    v->trace.reuses = 0;
    v->acquired = slot;
    return true;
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
    if (!acquire(v)) return false;

    // A live shared target already forces retirement in present_nvtegra,
    // even on the transition back to direct video. Finish that wait here
    // so the owner can drain decodes again before choosing a picture.
    // Keep the submit-time checks for changed plans, pools and stale draws.
    if (early_post && overlap && ar_video_pending_post(v))
        return retire_slot(v, &v->slots[v->last]);
    return true;
}
