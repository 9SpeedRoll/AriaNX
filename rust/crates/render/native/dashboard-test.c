// Standalone CPU fixture. Build with cl /std:c11 /MT /W4 /WX dashboard-test.c
#ifdef NDEBUG
#error This test requires assertions
#endif
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include "dashboard.h"

static void mark(uint8_t *map, uint32_t w, uint32_t h, DashboardRect r, uint8_t id) {
    assert(r.w && r.h && r.x < w && r.w <= w - r.x && r.y < h && r.h <= h - r.y);
    for (uint32_t y = r.y; y < r.y + r.h; ++y) {
        for (uint32_t x = r.x; x < r.x + r.w; ++x) {
            assert(!map[y * w + x]); // No double draws.
            map[y * w + x] = id;
        }
    }
}

static void verify_clip(const Dashboard *d, uint32_t w, uint32_t h, const uint32_t clip[4]) {
    uint8_t *map = calloc(w * h, 1);
    assert(map);
    mark(map, w, h, d->panel[0], 1);
    mark(map, w, h, d->panel[1], 2);
    for (unsigned i = 0; i < DASH_GUTTERS; ++i) {
        DashboardRect r = d->gutter[i];
        if (dashboard_clip(&r, clip)) mark(map, w, h, r, 3);
    }
    for (uint32_t y = 0; y < h; ++y) {
        for (uint32_t x = 0; x < w; ++x) {
            uint32_t u = x * 1280 / w, v = y * 720 / h;
            bool band = v >= 34 && v < 686;
            bool in_clip = x >= clip[0] && x - clip[0] < clip[2]
                        && y >= clip[1] && y - clip[1] < clip[3];
            unsigned expected = band && u >= 36 && u < 546 ? 1 :
                                band && u >= 570 && u < 1244 ? 2 :
                                in_clip ? 3 : 0;
            assert(map[y * w + x] == expected);
        }
    }
    free(map);
}

static void verify_upload(const Dashboard *d, uint32_t w, uint32_t h, uint32_t pitch) {
    uint32_t stride = w * 4;
    uint8_t *src = malloc(stride * h), *a = malloc(pitch * h), *b = malloc(pitch * h);
    assert(src && a && b);
    // Two surfaces that lag each other, as in the renderer.
    uint64_t first[2] = {0}, second[2] = {0};
    uint64_t key[2] = {UINT64_C(0x100000001), 5};
    memset(src, 1, stride * h);
    memset(a, 0x77, pitch * h);
    memset(b, 0x77, pitch * h);
    assert(dashboard_missing(key, first) == 4);
    dashboard_upload(d, key, first, a, pitch, src, stride, w, h);
    assert(!dashboard_missing(key, first));
    // Poison every pixel in the input to catch any over-copy. A new live
    // panel leaves the menu alone, a scrolled menu leaves the live panel.
    memset(src, 2, stride * h);
    key[1]++;
    assert(dashboard_missing(key, first) == 2);
    dashboard_upload(d, key, first, a, pitch, src, stride, w, h);
    memset(src, 3, stride * h);
    key[0] = 1; // The low 32 bits match the old key.
    assert(dashboard_missing(key, first) == 1);
    dashboard_upload(d, key, first, a, pitch, src, stride, w, h);
    memset(src, 4, stride * h);
    dashboard_upload(d, key, first, a, pitch, src, stride, w, h);
    // The same keys on a second surface still require a complete first copy.
    dashboard_upload(d, key, second, b, pitch, src, stride, w, h);
    assert(!memcmp(first, key, sizeof(key)) && !memcmp(second, key, sizeof(key)));
    for (uint32_t y = 0; y < h; ++y) {
        for (uint32_t x = 0; x < pitch; ++x) {
            uint32_t u = x / 4 * 1280 / w, v = y * 720 / h;
            bool band = v >= 34 && v < 686;
            bool left = band && u >= 36 && u < 546, right = band && u >= 570 && u < 1244;
            assert(a[y * pitch + x] == (x >= stride ? 0x77 : left ? 3 : right ? 2 : 1));
            assert(b[y * pitch + x] == (x >= stride ? 0x77 : 4));
        }
    }
    // Ordinary uploads always copy everything, even twice in a row.
    for (unsigned i = 5; i <= 6; ++i) {
        memset(src, (int)i, stride * h);
        dashboard_upload(d, NULL, second, b, pitch, src, stride, w, h);
        assert(!second[0] && !second[1]);
        for (uint32_t y = 0; y < h; ++y)
            assert(!memcmp(b + y * pitch, src + y * stride, stride));
    }
    free(a);
    free(b);
    free(src);
}

static void check(uint32_t w, uint32_t h) {
    Dashboard d;
    uint32_t dst[4] = {0, 0, w, h};
    assert(!dashboard_layout(&d, w, h, w * 4 + 4, dst, w, h));
    assert(!dashboard_layout(&d, w, h, w * 4, dst, w, h - 1));
    assert(!dashboard_layout(&d, w, h, w * 4, dst, w - 1, h));
    for (unsigned i = 0; i < 4; ++i) {
        dst[i]++;
        assert(!dashboard_layout(&d, w, h, w * 4, dst, w, h));
        dst[i]--;
    }
    assert(dashboard_layout(&d, w, h, w * 4, dst, w, h));
    uint32_t clips[][4] = {
        {0, 0, w, h}, {0, 33, w, h - 66}, {120, 0, w - 240, h},
        {36, 34, 510, 652}, {533, 48, 190, 545}, {0, 0, 0, 0},
        {w - 1, h - 1, 1, 1}, {w, h, 1, 1},
        {1, 2, UINT32_MAX, UINT32_MAX}, {UINT32_MAX, UINT32_MAX, 5, 8}
    };
    for (unsigned i = 0; i < sizeof(clips) / sizeof(*clips); ++i)
        verify_clip(&d, w, h, clips[i]);
    verify_upload(&d, w, h, w * 4);
    verify_upload(&d, w, h, w * 4 + 64);
    uint32_t left = d.panel[0].w * d.panel[0].h, right = d.panel[1].w * d.panel[1].h;
    printf("%ux%u: %u visible video pixels, %u opaque panel pixels, %u menu bytes, %u live bytes\n",
           w, h, w * h - left - right, left + right, left * 4, right * 4);
}

int main(void) {
    Dashboard d;
    uint32_t dst[4] = {0, 0, 960, 540};
    assert(!dashboard_layout(&d, 960, 540, 960 * 4, dst, 960, 540));
    check(1280, 720);
    check(1920, 1080);
    return 0;
}
