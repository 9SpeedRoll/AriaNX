// Shared by the Switch renderer and the Windows geometry / upload fixture.
#pragma once
#include <stdbool.h>
#include <stdint.h>
#include <string.h>

typedef struct {
    uint32_t x, y, w, h;
} DashboardRect;

enum { DASH_PANELS = 2, DASH_GUTTERS = 5 };
typedef struct {
    DashboardRect panel[DASH_PANELS], gutter[DASH_GUTTERS];
} Dashboard;

// The caller guarantees opaque panels and straight black at alpha 160
// outside them. Only use the fast path for an exact 1:1 native canvas.
static inline bool dashboard_layout(Dashboard *d, uint32_t w, uint32_t h, uint32_t stride,
                                    const uint32_t dst[4], uint32_t screen_w, uint32_t screen_h) {
    if (!((w == 1280 && h == 720) || (w == 1920 && h == 1080)) ||
        w != screen_w || h != screen_h || stride != w * 4 ||
        dst[0] || dst[1] || dst[2] != w || dst[3] != h) return false;
    // Every edge is even, so the docked scale is exact.
    const uint32_t scale = w / 640;
    const uint32_t x = 36 * scale / 2, y = 34 * scale / 2;
    const uint32_t left = 510 * scale / 2, right = 674 * scale / 2;
    const uint32_t mid = 570 * scale / 2, height = h - 2 * y;
    d->panel[0] = (DashboardRect){x, y, left, height};
    d->panel[1] = (DashboardRect){mid, y, right, height};
    d->gutter[0] = (DashboardRect){0, 0, w, y};
    d->gutter[1] = (DashboardRect){0, h - y, w, y};
    d->gutter[2] = (DashboardRect){0, y, x, height};
    d->gutter[3] = (DashboardRect){x + left, y, mid - x - left, height};
    d->gutter[4] = (DashboardRect){mid + right, y, x, height};
    return true;
}

// Intersect with the existing video scissor, keeping its viewport and UVs.
// Compare distances to edges without overflowing an arbitrary input clip.
static inline bool dashboard_clip(DashboardRect *r, const uint32_t clip[4]) {
    const uint32_t x = r->x > clip[0] ? r->x : clip[0];
    const uint32_t y = r->y > clip[1] ? r->y : clip[1];
    if (x >= r->x + r->w || y >= r->y + r->h ||
        x - clip[0] >= clip[2] || y - clip[1] >= clip[3]) return false;
    const uint32_t w = clip[2] - (x - clip[0]), h = clip[3] - (y - clip[1]);
    const uint32_t rw = r->x + r->w - x, rh = r->y + r->h - y;
    *r = (DashboardRect){x, y, w < rw ? w : rw, h < rh ? h : rh};
    return true;
}

// Panels to copy into a surface, the wider live one counting double.
// A surface that never held a complete dashboard needs every pixel.
static inline unsigned dashboard_missing(const uint64_t key[DASH_PANELS],
                                         const uint64_t saved[DASH_PANELS]) {
    if (!saved[0]) return 4;
    return (key[0] != saved[0]) + 2 * (key[1] != saved[1]);
}

// Only called on an idle surface. The keys describe the panels in this
// particular surface, which can lag the most recently submitted one. Both are
// nonzero, or key is NULL for an ordinary upload. The gutters never change.
static inline void dashboard_upload(const Dashboard *d, const uint64_t key[DASH_PANELS],
                                    uint64_t saved[DASH_PANELS],
                                    uint8_t *out, uint32_t pitch, const uint8_t *rgba,
                                    uint32_t stride, uint32_t w, uint32_t h) {
    if (key && saved[0]) {
        for (unsigned i = 0; i < DASH_PANELS; ++i) {
            if (key[i] == saved[i]) continue;
            const DashboardRect r = d->panel[i];
            for (uint32_t y = r.y; y < r.y + r.h; ++y)
                memcpy(out + y * pitch + 4 * r.x, rgba + y * stride + 4 * r.x, 4 * r.w);
        }
    } else if (pitch == stride && stride == w * 4) {
        memcpy(out, rgba, stride * h);
    } else {
        for (uint32_t y = 0; y < h; ++y)
            memcpy(out + y * pitch, rgba + y * stride, w * 4);
    }
    for (unsigned i = 0; i < DASH_PANELS; ++i) saved[i] = key ? key[i] : 0;
}
