#pragma once
#include <stdbool.h>
#include <stdint.h>
#include <string.h>

// The last queued image owns the black bars. Reuse them only while video
// covers the same pixels and the overlay cannot leave anything in the bars.
typedef struct {
    float viewport[4];
    uint32_t scissor[4];
} VideoCoverage;

static bool same_coverage(const VideoCoverage *old, const float viewport[4],
                          const uint32_t scissor[4]) {
    return !memcmp(old->viewport, viewport, sizeof(old->viewport)) &&
           !memcmp(old->scissor, scissor, sizeof(old->scissor));
}

static bool video_covers_overlay(const float v[4], const uint32_t s[4],
                                 uint32_t x, uint32_t y, uint32_t w, uint32_t h) {
    // Scissors round outward. Test the fractional viewport as well.
    return x >= s[0] && y >= s[1] && (uint64_t)x + w <= (uint64_t)s[0] + s[2] &&
           (uint64_t)y + h <= (uint64_t)s[1] + s[3] &&
           x >= v[0] && y >= v[1] && (double)x + w <= (double)v[0] + v[2] &&
           (double)y + h <= (double)v[1] + v[3];
}

static bool clear_pass(bool screen, bool update) {
    return !screen || !update;
}
