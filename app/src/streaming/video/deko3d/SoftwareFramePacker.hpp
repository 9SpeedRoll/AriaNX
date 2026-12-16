#pragma once

#include <cstddef>
#include <cstdint>
#include <cstring>

#if defined(__aarch64__) || defined(__ARM_NEON)
#include <arm_neon.h>
#endif

extern "C" {
#include <libavutil/pixfmt.h>
}

namespace artemis::video {

struct SoftwarePlaneLayout {
    size_t lumaWidth = 0;
    size_t lumaHeight = 0;
    size_t chromaWidth = 0;
    size_t chromaHeight = 0;
    size_t lumaBytes = 0;
    size_t chromaOffset = 0;
    size_t chromaBytes = 0;
    size_t totalBytes = 0;
};

constexpr size_t alignUpSize(size_t value, size_t alignment) {
    return alignment > 1 ? ((value + alignment - 1) & ~(alignment - 1)) : value;
}

inline SoftwarePlaneLayout computeSoftwarePlaneLayout(int width, int height,
                                                      size_t alignment = 256) {
    SoftwarePlaneLayout layout{};
    if (width <= 0 || height <= 0) {
        return layout;
    }

    layout.lumaWidth = static_cast<size_t>(width);
    layout.lumaHeight = static_cast<size_t>(height);
    layout.chromaWidth = static_cast<size_t>((width + 1) / 2);
    layout.chromaHeight = static_cast<size_t>((height + 1) / 2);
    layout.lumaBytes = layout.lumaWidth * layout.lumaHeight;
    layout.chromaOffset = alignUpSize(layout.lumaBytes, alignment);
    layout.chromaBytes = layout.chromaWidth * 2 * layout.chromaHeight;
    layout.totalBytes =
        alignUpSize(layout.chromaOffset + layout.chromaBytes, alignment);
    return layout;
}

inline bool isSupportedSoftwarePixelFormat(int avPixFmt) {
    switch (avPixFmt) {
    case AV_PIX_FMT_YUV420P:
    case AV_PIX_FMT_YUVJ420P:
    case AV_PIX_FMT_NV12:
    case AV_PIX_FMT_YUV420P10LE:
    case AV_PIX_FMT_P010LE:
        return true;
    default:
        return false;
    }
}

namespace detail {

inline void copyPlaneRows(const uint8_t* src, int srcLinesize, uint8_t* dst,
                          size_t rowBytes, size_t rows) {
    if (srcLinesize == static_cast<int>(rowBytes)) {
        std::memcpy(dst, src, rowBytes * rows);
        return;
    }
    for (size_t y = 0; y < rows; ++y) {
        const ptrdiff_t srcOffset =
            static_cast<ptrdiff_t>(y) * static_cast<ptrdiff_t>(srcLinesize);
#if defined(__GNUC__) || defined(__clang__)
        if (y + 1 < rows) {
            __builtin_prefetch(src + srcOffset + srcLinesize, 0, 0);
        }
#endif
        std::memcpy(dst + y * rowBytes, src + srcOffset, rowBytes);
    }
}

inline void interleaveChromaRow8(const uint8_t* srcU, const uint8_t* srcV,
                                 uint8_t* dstUV, size_t chromaWidth) {
    size_t x = 0;
#if defined(__aarch64__) || defined(__ARM_NEON)
    // Process 32 chroma pairs (64 bytes = one Cortex-A57 cacheline / WC burst)
    // per iteration to maximize throughput into write-combined staging memory.
    for (; x + 32 <= chromaWidth; x += 32) {
        __builtin_prefetch(srcU + x + 128, 0, 0);
        __builtin_prefetch(srcV + x + 128, 0, 0);
        uint8x16x2_t uv0;
        uv0.val[0] = vld1q_u8(srcU + x);
        uv0.val[1] = vld1q_u8(srcV + x);
        uint8x16x2_t uv1;
        uv1.val[0] = vld1q_u8(srcU + x + 16);
        uv1.val[1] = vld1q_u8(srcV + x + 16);
        vst2q_u8(dstUV + x * 2, uv0);
        vst2q_u8(dstUV + x * 2 + 32, uv1);
    }
    for (; x + 16 <= chromaWidth; x += 16) {
        uint8x16x2_t uv;
        uv.val[0] = vld1q_u8(srcU + x);
        uv.val[1] = vld1q_u8(srcV + x);
        vst2q_u8(dstUV + x * 2, uv);
    }
    for (; x + 8 <= chromaWidth; x += 8) {
        uint8x8x2_t uv;
        uv.val[0] = vld1_u8(srcU + x);
        uv.val[1] = vld1_u8(srcV + x);
        vst2_u8(dstUV + x * 2, uv);
    }
#endif
    for (; x < chromaWidth; ++x) {
        dstUV[x * 2 + 0] = srcU[x];
        dstUV[x * 2 + 1] = srcV[x];
    }
}

template <int ShiftBits>
inline void downshiftPlaneRow16To8(const uint8_t* srcRowBytes, uint8_t* dstRow,
                                   size_t count) {
    const auto* src16 = reinterpret_cast<const uint16_t*>(srcRowBytes);
    size_t x = 0;
#if defined(__aarch64__) || defined(__ARM_NEON)
    for (; x + 16 <= count; x += 16) {
        const uint8x8_t lo = vshrn_n_u16(vld1q_u16(src16 + x), ShiftBits);
        const uint8x8_t hi = vshrn_n_u16(vld1q_u16(src16 + x + 8), ShiftBits);
        vst1q_u8(dstRow + x, vcombine_u8(lo, hi));
    }
    for (; x + 8 <= count; x += 8) {
        vst1_u8(dstRow + x, vshrn_n_u16(vld1q_u16(src16 + x), ShiftBits));
    }
#endif
    for (; x < count; ++x) {
        dstRow[x] = static_cast<uint8_t>(src16[x] >> ShiftBits);
    }
}

inline void downshiftAndInterleaveChromaRow10To8(const uint8_t* srcUBytes,
                                                 const uint8_t* srcVBytes,
                                                 uint8_t* dstUV,
                                                 size_t chromaWidth) {
    const auto* srcU = reinterpret_cast<const uint16_t*>(srcUBytes);
    const auto* srcV = reinterpret_cast<const uint16_t*>(srcVBytes);
    size_t x = 0;
#if defined(__aarch64__) || defined(__ARM_NEON)
    for (; x + 16 <= chromaWidth; x += 16) {
        const uint8x8_t uLo = vshrn_n_u16(vld1q_u16(srcU + x), 2);
        const uint8x8_t uHi = vshrn_n_u16(vld1q_u16(srcU + x + 8), 2);
        const uint8x8_t vLo = vshrn_n_u16(vld1q_u16(srcV + x), 2);
        const uint8x8_t vHi = vshrn_n_u16(vld1q_u16(srcV + x + 8), 2);
        uint8x16x2_t uv;
        uv.val[0] = vcombine_u8(uLo, uHi);
        uv.val[1] = vcombine_u8(vLo, vHi);
        vst2q_u8(dstUV + x * 2, uv);
    }
    for (; x + 8 <= chromaWidth; x += 8) {
        uint8x8x2_t uv;
        uv.val[0] = vshrn_n_u16(vld1q_u16(srcU + x), 2);
        uv.val[1] = vshrn_n_u16(vld1q_u16(srcV + x), 2);
        vst2_u8(dstUV + x * 2, uv);
    }
#endif
    for (; x < chromaWidth; ++x) {
        dstUV[x * 2 + 0] = static_cast<uint8_t>(srcU[x] >> 2);
        dstUV[x * 2 + 1] = static_cast<uint8_t>(srcV[x] >> 2);
    }
}

} // namespace detail

// Packs a CPU-backed YUV frame into tightly packed R8 luma + RG8 interleaved
// chroma buffers for Deko3D upload.
inline bool packSoftwareFrameToNV12(const uint8_t* const srcData[4],
                                    const int srcLinesize[4], int width,
                                    int height, int avPixFmt, uint8_t* dstLuma,
                                    uint8_t* dstChroma) {
    if (!srcData || !srcLinesize || !dstLuma || !dstChroma || width <= 0 ||
        height <= 0) {
        return false;
    }

    const size_t w = static_cast<size_t>(width);
    const size_t h = static_cast<size_t>(height);
    const size_t cw = static_cast<size_t>((width + 1) / 2);
    const size_t ch = static_cast<size_t>((height + 1) / 2);

    switch (avPixFmt) {
    case AV_PIX_FMT_YUV420P:
    case AV_PIX_FMT_YUVJ420P: {
        if (!srcData[0] || !srcData[1] || !srcData[2]) {
            return false;
        }
        detail::copyPlaneRows(srcData[0], srcLinesize[0], dstLuma, w, h);
        const size_t dstChromaRowBytes = cw * 2;
        for (size_t y = 0; y < ch; ++y) {
            const uint8_t* srcU =
                srcData[1] + static_cast<ptrdiff_t>(y) * srcLinesize[1];
            const uint8_t* srcV =
                srcData[2] + static_cast<ptrdiff_t>(y) * srcLinesize[2];
            detail::interleaveChromaRow8(srcU, srcV,
                                         dstChroma + y * dstChromaRowBytes, cw);
        }
        return true;
    }
    case AV_PIX_FMT_NV12: {
        if (!srcData[0] || !srcData[1]) {
            return false;
        }
        detail::copyPlaneRows(srcData[0], srcLinesize[0], dstLuma, w, h);
        detail::copyPlaneRows(srcData[1], srcLinesize[1], dstChroma, cw * 2,
                              ch);
        return true;
    }
    case AV_PIX_FMT_YUV420P10LE: {
        if (!srcData[0] || !srcData[1] || !srcData[2]) {
            return false;
        }
        for (size_t y = 0; y < h; ++y) {
            const uint8_t* srcY =
                srcData[0] + static_cast<ptrdiff_t>(y) * srcLinesize[0];
            detail::downshiftPlaneRow16To8<2>(srcY, dstLuma + y * w, w);
        }
        const size_t dstChromaRowBytes = cw * 2;
        for (size_t y = 0; y < ch; ++y) {
            const uint8_t* srcU =
                srcData[1] + static_cast<ptrdiff_t>(y) * srcLinesize[1];
            const uint8_t* srcV =
                srcData[2] + static_cast<ptrdiff_t>(y) * srcLinesize[2];
            detail::downshiftAndInterleaveChromaRow10To8(
                srcU, srcV, dstChroma + y * dstChromaRowBytes, cw);
        }
        return true;
    }
    case AV_PIX_FMT_P010LE: {
        if (!srcData[0] || !srcData[1]) {
            return false;
        }
        for (size_t y = 0; y < h; ++y) {
            const uint8_t* srcY =
                srcData[0] + static_cast<ptrdiff_t>(y) * srcLinesize[0];
            detail::downshiftPlaneRow16To8<8>(srcY, dstLuma + y * w, w);
        }
        const size_t chromaComponents = cw * 2;
        for (size_t y = 0; y < ch; ++y) {
            const uint8_t* srcUV =
                srcData[1] + static_cast<ptrdiff_t>(y) * srcLinesize[1];
            detail::downshiftPlaneRow16To8<8>(
                srcUV, dstChroma + y * chromaComponents, chromaComponents);
        }
        return true;
    }
    default:
        return false;
    }
}

} // namespace artemis::video
