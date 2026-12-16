#include "SoftwareFramePacker.hpp"

#include <cstdint>
#include <cstdlib>
#include <iostream>
#include <vector>

using artemis::video::computeSoftwarePlaneLayout;
using artemis::video::isSupportedSoftwarePixelFormat;
using artemis::video::packSoftwareFrameToNV12;

namespace {

void check(bool condition, const char* message) {
    if (!condition) {
        std::cerr << "software_frame_packer_test failed: " << message << '\n';
        std::exit(EXIT_FAILURE);
    }
}

void testLayout() {
    const auto layout = computeSoftwarePlaneLayout(1280, 720, 64);
    check(layout.lumaWidth == 1280 && layout.lumaHeight == 720, "720p luma dims");
    check(layout.chromaWidth == 640 && layout.chromaHeight == 360, "720p chroma dims");
    check(layout.lumaBytes == 1280u * 720u, "720p luma bytes");
    check(layout.chromaOffset % 64 == 0, "chroma offset aligned");
    check(layout.chromaBytes == 640u * 2u * 360u, "720p RG8 chroma bytes");
    check(layout.totalBytes >= layout.chromaOffset + layout.chromaBytes, "total bytes");

    const auto invalid = computeSoftwarePlaneLayout(0, 720, 64);
    check(invalid.totalBytes == 0, "zero width yields empty layout");
}

void testYuv420pWithStridePadding() {
    // Chroma width 70 (140 luma pixels) exercises 32-wide, 16-wide, 8-wide,
    // and scalar tail paths in interleaveChromaRow8 with strided rows.
    constexpr int w = 140;
    constexpr int h = 8;
    constexpr int cw = w / 2;
    constexpr int ch = h / 2;
    constexpr int yStride = 160;
    constexpr int uvStride = 96;

    std::vector<uint8_t> srcY(static_cast<size_t>(yStride * h), 0xEE);
    std::vector<uint8_t> srcU(static_cast<size_t>(uvStride * ch), 0xDD);
    std::vector<uint8_t> srcV(static_cast<size_t>(uvStride * ch), 0xCC);

    for (int y = 0; y < h; ++y) {
        for (int x = 0; x < w; ++x) {
            srcY[static_cast<size_t>(y * yStride + x)] =
                static_cast<uint8_t>((y * 37 + x) & 0xFF);
        }
    }
    for (int y = 0; y < ch; ++y) {
        for (int x = 0; x < cw; ++x) {
            srcU[static_cast<size_t>(y * uvStride + x)] =
                static_cast<uint8_t>(16 + y * 19 + x);
            srcV[static_cast<size_t>(y * uvStride + x)] =
                static_cast<uint8_t>(128 + y * 11 + x);
        }
    }

    const uint8_t* data[4] = {srcY.data(), srcU.data(), srcV.data(), nullptr};
    const int linesize[4] = {yStride, uvStride, uvStride, 0};

    std::vector<uint8_t> dstY(static_cast<size_t>(w * h), 0);
    std::vector<uint8_t> dstUV(static_cast<size_t>(cw * 2 * ch), 0);

    check(isSupportedSoftwarePixelFormat(AV_PIX_FMT_YUV420P), "YUV420P supported");
    check(packSoftwareFrameToNV12(data, linesize, w, h, AV_PIX_FMT_YUV420P,
                                  dstY.data(), dstUV.data()),
          "YUV420P pack succeeds");

    for (int y = 0; y < h; ++y) {
        for (int x = 0; x < w; ++x) {
            const uint8_t expected = static_cast<uint8_t>((y * 37 + x) & 0xFF);
            check(dstY[static_cast<size_t>(y * w + x)] == expected, "Y mismatch");
        }
    }
    for (int y = 0; y < ch; ++y) {
        for (int x = 0; x < cw; ++x) {
            const size_t idx = static_cast<size_t>(y * cw * 2 + x * 2);
            check(dstUV[idx + 0] == static_cast<uint8_t>(16 + y * 19 + x), "U mismatch");
            check(dstUV[idx + 1] == static_cast<uint8_t>(128 + y * 11 + x), "V mismatch");
        }
    }
}

void testNv12() {
    constexpr int w = 16;
    constexpr int h = 4;
    constexpr int yStride = 32;
    constexpr int uvStride = 32;
    std::vector<uint8_t> srcY(static_cast<size_t>(yStride * h), 0);
    std::vector<uint8_t> srcUV(static_cast<size_t>(uvStride * (h / 2)), 0);
    for (int y = 0; y < h; ++y) {
        for (int x = 0; x < w; ++x) {
            srcY[static_cast<size_t>(y * yStride + x)] = static_cast<uint8_t>(x + y * 16);
        }
    }
    for (int y = 0; y < h / 2; ++y) {
        for (int x = 0; x < w; ++x) {
            srcUV[static_cast<size_t>(y * uvStride + x)] = static_cast<uint8_t>(200 - x - y * 8);
        }
    }

    const uint8_t* data[4] = {srcY.data(), srcUV.data(), nullptr, nullptr};
    const int linesize[4] = {yStride, uvStride, 0, 0};
    std::vector<uint8_t> dstY(static_cast<size_t>(w * h), 0);
    std::vector<uint8_t> dstUV(static_cast<size_t>(w * (h / 2)), 0);

    check(packSoftwareFrameToNV12(data, linesize, w, h, AV_PIX_FMT_NV12,
                                  dstY.data(), dstUV.data()),
          "NV12 pack succeeds");
    check(dstY[0] == 0 && dstY[w * h - 1] == static_cast<uint8_t>((h - 1) * 16 + (w - 1)),
          "NV12 Y values");
    check(dstUV[0] == 200 && dstUV[w + 1] == static_cast<uint8_t>(200 - 1 - 8),
          "NV12 UV values");
}

void testYuv420p10Le() {
    // Chroma width 26 (52 luma pixels) exercises 16-wide, 8-wide, and scalar tail.
    constexpr int w = 52;
    constexpr int h = 4;
    constexpr int cw = w / 2;
    constexpr int ch = h / 2;
    std::vector<uint16_t> srcY(static_cast<size_t>(w * h));
    std::vector<uint16_t> srcU(static_cast<size_t>(cw * ch));
    std::vector<uint16_t> srcV(static_cast<size_t>(cw * ch));
    for (size_t i = 0; i < srcY.size(); ++i) {
        srcY[i] = static_cast<uint16_t>(((i * 5) & 0xFF) << 2);
    }
    for (size_t i = 0; i < srcU.size(); ++i) {
        srcU[i] = static_cast<uint16_t>(((40 + i) & 0xFF) << 2);
        srcV[i] = static_cast<uint16_t>(((160 + i) & 0xFF) << 2);
    }

    const uint8_t* data[4] = {
        reinterpret_cast<const uint8_t*>(srcY.data()),
        reinterpret_cast<const uint8_t*>(srcU.data()),
        reinterpret_cast<const uint8_t*>(srcV.data()),
        nullptr,
    };
    const int linesize[4] = {w * 2, cw * 2, cw * 2, 0};
    std::vector<uint8_t> dstY(static_cast<size_t>(w * h), 0);
    std::vector<uint8_t> dstUV(static_cast<size_t>(cw * 2 * ch), 0);

    check(packSoftwareFrameToNV12(data, linesize, w, h, AV_PIX_FMT_YUV420P10LE,
                                  dstY.data(), dstUV.data()),
          "YUV420P10LE pack succeeds");
    check(dstY[7] == static_cast<uint8_t>((7 * 5) & 0xFF), "10-bit Y downshift");
    check(dstUV[6] == static_cast<uint8_t>(40 + 3), "10-bit U downshift");
    check(dstUV[7] == static_cast<uint8_t>(160 + 3), "10-bit V downshift");
}

void testUnsupportedFormatRejected() {
    uint8_t dummy[16] = {};
    const uint8_t* data[4] = {dummy, dummy, dummy, nullptr};
    const int linesize[4] = {4, 4, 4, 0};
    uint8_t outY[16] = {};
    uint8_t outUV[16] = {};
    check(!isSupportedSoftwarePixelFormat(AV_PIX_FMT_RGB24), "RGB24 unsupported");
    check(!packSoftwareFrameToNV12(data, linesize, 4, 4, AV_PIX_FMT_RGB24,
                                   outY, outUV),
          "RGB24 pack rejected");
}

} // namespace

int main() {
    testLayout();
    testYuv420pWithStridePadding();
    testNv12();
    testYuv420p10Le();
    testUnsupportedFormatRejected();
    return 0;
}
