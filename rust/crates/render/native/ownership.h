#pragma once
// Test builds only. This is a snapshot of identities, never an additional
// FFmpeg reference or an owner of GPU memory. Only the display thread uses it.
#if ARTEMIS_FENCE_CHECKS
typedef struct {
    const AVBufferRef *pin;
    const void *buffer, *data, *source, *layer;
    bool live;
} FenceOwner;

// Keep a recognizable PC and the reason in x0, object address in x1.
// No heap allocation, lock, formatting or SD access on the failure path.
#ifdef __SWITCH__
__attribute__((noinline, noclone, noreturn))
void ar_video_ownership_fault(unsigned reason, const void *object) {
    __asm__ volatile("brk #0xa19" :: "r"(reason), "r"(object) : "memory");
    __builtin_unreachable();
}
#endif

static inline unsigned ownership_error(const FenceOwner *owner, bool pending,
                                      const AVBufferRef *pin, const void *source, const void *layer) {
    if (owner->live != pending) return 1;
    if (!pending) return pin || source || layer ? 2 : 0;
    if (owner->pin != pin || owner->source != source || owner->layer != layer) return 3;
    if (pin && (owner->buffer != pin->buffer || owner->data != pin->data)) return 4;
    return 0;
}

static inline void capture_owner(FenceOwner *owner, bool pending, const AVBufferRef *pin,
                                 const void *source, const void *layer) {
    if (pending || owner->live) ar_video_ownership_fault(5, owner);
    if (!!pin != !!source || (pin && (!pin->buffer || !pin->data)))
        ar_video_ownership_fault(6, owner);
    *owner = (FenceOwner){pin, pin ? pin->buffer : NULL, pin ? pin->data : NULL,
                          source, layer, true};
}

#define FENCE_OWNER_FIELD FenceOwner owner;
#define CAPTURE_OWNER(s) capture_owner(&(s)->owner, (s)->pending, (s)->held, (s)->source, (s)->layer)
#define VERIFY_OWNER(s) do { \
    unsigned fault = ownership_error(&(s)->owner, (s)->pending, (s)->held, (s)->source, (s)->layer); \
    if (fault) ar_video_ownership_fault(fault, (s)); \
} while (0)
#define FORGET_OWNER(s) ((s)->owner = (FenceOwner){0})
#define REQUIRE_OWNER(condition, code, object) do { \
    if (!(condition)) ar_video_ownership_fault(code, object); \
} while (0)
#else
#define FENCE_OWNER_FIELD
#define CAPTURE_OWNER(s) ((void)0)
#define VERIFY_OWNER(s) ((void)0)
#define FORGET_OWNER(s) ((void)0)
#define REQUIRE_OWNER(condition, code, object) ((void)0)
#endif
