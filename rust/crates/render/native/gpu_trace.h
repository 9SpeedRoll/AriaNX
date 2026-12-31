#pragma once

// Metadata travels with the command slot. The video frame can be redrawn
// multiple times, and a swapchain image can outlive the preparation attempt.
typedef struct {
    int64_t frame, kind;
} TraceTag;

// Field order matches GPU_TRACE_COLUMNS. All timestamps are raw ticks.
typedef struct {
    int64_t id, frame, kind, cmd_slot, image_slot, prepare_reuses;
    int64_t acquire_start, acquire_end, submit_start, submit_end;
    int64_t present_start, present_end, fence_start, fence_end;
    int64_t gpu_start, gpu_end, calibration_start, calibration_gpu, calibration_end, dropped;
} GpuRow;
_Static_assert(sizeof(TraceTag) == 16 && sizeof(GpuRow) == 20 * sizeof(int64_t), "Rust GPU trace ABI");

// Single presentation owner. No allocations, frame references or GPU objects
// in the queue. At most two slots can retire during one preparation.
enum { GPU_TRACE_CAPACITY = 8 };
typedef struct {
    uint64_t acquired_at, acquired_until, reuses, last_present;
    uint64_t serial, last_calibration, dropped;
    GpuRow ready[GPU_TRACE_CAPACITY];
    unsigned head, count;
} GpuTrace;

static inline void gpu_trace_submit(GpuTrace *t, GpuRow *r, TraceTag tag, unsigned cmd, int image,
                                    uint64_t start, uint64_t end, uint64_t present, uint64_t done) {
    t->last_present = done;
    if (!tag.kind) return;
    *r = (GpuRow){
        .id = ++t->serial, .frame = tag.frame, .kind = tag.kind,
        .cmd_slot = cmd, .image_slot = image, .prepare_reuses = t->reuses,
        .acquire_start = t->acquired_at, .acquire_end = t->acquired_until,
        .submit_start = start, .submit_end = end, .present_start = present, .present_end = done,
    };
}

static inline void gpu_trace_retired(GpuTrace *t, GpuRow *r, uint64_t start, uint64_t end) {
    if (!r->id) return;
    r->fence_start = start;
    r->fence_end = end;
    if (t->count == GPU_TRACE_CAPACITY) {
        t->head = (t->head + 1) % GPU_TRACE_CAPACITY;
        t->count--;
        t->dropped++;
    }
    t->ready[(t->head + t->count) % GPU_TRACE_CAPACITY] = *r;
    t->count++;
    r->id = 0;
}

static inline bool gpu_trace_pop(GpuTrace *t, GpuRow *out) {
    if (!t->count) return false;
    *out = t->ready[t->head];
    out->dropped = t->dropped;
    t->head = (t->head + 1) % GPU_TRACE_CAPACITY;
    t->count--;
    return true;
}
