// Host-only timing replay. No Switch SDK or live stream needed.
#include "../video_timing.h"
#include "../video_loss.h"
#include <assert.h>
#include <stdio.h>

int main(void) {
    uint64_t out[37];
    ariaEnableTiming(1);
    ariaDuration(0, 0);
    ariaDuration(0, 16);
    ariaDuration(0, 17);
    ariaDuration(1, 524289);
    atomic_store(&ariaRcvbuf, 131072);
    atomic_fetch_add(&ariaTimeouts, 1);
    atomic_fetch_add(&ariaBytes, 1200);
    ariaTakeTiming(out);
    assert(out[0] == ((UINT64_C(2) << 32) | 16));
    assert(out[1] == ((UINT64_C(1) << 32) | 17));
    assert(out[33] == ((UINT64_C(1) << 32) | 524289));
    assert(out[34] == 1 && out[35] == 1200 && out[36] == 131072);
    ariaTakeTiming(out);
    for (unsigned i = 0; i < 36; ++i) assert(out[i] == 0);
    assert(out[36] == 131072);
    ariaEnableTiming(0);
    ariaTakeTiming(out);
    assert(!out[36] && !atomic_load(&ariaMeasure));

    // A packet arriving 64 positions late is counted missing even if it arrives.
    AriaSequence seq = {0};
    unsigned lost = 0;
    for (unsigned i = 0; i < 200; ++i) {
        if (i != 5) lost += ariaSequence(&seq, (uint16_t)i).missing;
        if (i == 69) lost += ariaSequence(&seq, 5).missing;
    }
    assert(lost == 1);
    puts("Timing bins, reset, overflow and late delivery passed");
}
