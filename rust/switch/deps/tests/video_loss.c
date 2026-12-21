// Host replay of the header compiled into the Switch video receiver.
#include "../video_loss.h"
#include <assert.h>
#include <stdio.h>

static void check(AriaSequence *s, uint16_t seq, unsigned expected, unsigned missing) {
    AriaDelta d = ariaSequence(s, seq);
    assert(d.expected == expected && d.missing == missing);
}

int main(void) {
    AriaSequence s = {0};
    check(&s, 65534, 1, 0);
    check(&s, 0, 0, 0);
    check(&s, 0, 0, 0);
    check(&s, 65535, 2, 0);
    check(&s, 1, 1, 0);
    check(&s, 1, 0, 0);
    for (unsigned i = 3; i < 66; ++i) check(&s, (uint16_t)i, 0, 0);
    check(&s, 66, 65, 1);
    check(&s, 2, 0, 0);
    // A burst exceeding the bitmap, with packets already held behind a gap.
    check(&s, 68, 0, 0);
    check(&s, 69, 0, 0);
    check(&s, 200, 70, 68);
    for (unsigned i = 137; i < 199; ++i) check(&s, (uint16_t)i, 1, 0);
    check(&s, 199, 2, 0);

    // Cross multiple sequence wraps. Drop every 17th packet, reverse pairs
    // and duplicate every delivered packet. Flush the trailing gap in order.
    AriaSequence replay = {0};
    unsigned expected = 0, missing = 0, dropped = 0;
    check(&replay, 0, 1, 0);
    for (unsigned i = 1; i <= 200000; i += 2) {
        for (unsigned j = i + 1; j >= i; --j) {
            if (j % 17 == 0) { ++dropped; continue; }
            AriaDelta d = ariaSequence(&replay, (uint16_t)j);
            expected += d.expected;
            missing += d.missing;
            check(&replay, (uint16_t)j, 0, 0);
        }
    }
    for (unsigned i = 200001; i <= 200064; ++i) {
        AriaDelta d = ariaSequence(&replay, (uint16_t)i);
        expected += d.expected;
        missing += d.missing;
    }
    assert(expected == 200064 && missing == dropped);
    printf("%u expected, %u missing, %u induced losses\n", expected, missing, dropped);
}
