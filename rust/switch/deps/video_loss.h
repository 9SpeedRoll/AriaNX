#pragma once
#include <stdint.h>

// Called only on the video receive thread, before FEC can synthesize packets.
// Bit i means we have received (next + i). Hold a gap for 63 later sequence
// numbers. When it falls off the back, count it once, even across wrap.
// No packet is buffered and no timer, queue or presentation decision changes.
typedef struct {
    uint64_t seen;
    uint16_t next;
    unsigned started;
} AriaSequence;

typedef struct {
    unsigned expected;
    unsigned missing;
} AriaDelta;

static inline AriaDelta ariaSequence(AriaSequence *s, uint16_t sequence) {
    AriaDelta delta = {0};
    if (!s->started) {
        s->started = 1;
        s->next = sequence;
    }
    unsigned offset = (uint16_t)(sequence - s->next);
    if (offset >= 0x8000) return delta; // already counted or too late
    if (offset >= 64) {
        unsigned advance = offset - 63;
        uint64_t retained = advance >= 64 ? 0 : s->seen >> advance;
        uint64_t expired = advance >= 64 ? s->seen : s->seen & ((UINT64_C(1) << advance) - 1);
        unsigned missing = advance;
        while (expired) {
            expired &= expired - 1;
            --missing;
        }
        delta.expected = advance;
        delta.missing = missing;
        s->seen = retained;
        s->next = (uint16_t)(s->next + advance);
        offset = 63;
    }
    s->seen |= UINT64_C(1) << offset;
    while (s->seen & 1) {
        ++delta.expected;
        ++s->next;
        s->seen >>= 1;
    }
    return delta;
}
