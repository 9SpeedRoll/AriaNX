#pragma once

#include <algorithm>

namespace artemis::streaming {

enum class DecoderThreadMode {
    Single,
    Slice,
    Av1Bounded,
};

struct DecoderThreadingPlan {
    int threadCount = 1;
    DecoderThreadMode mode = DecoderThreadMode::Single;
    bool useLowDelay = true;
    bool disableAv1FilmGrain = false;
};

// Switch / Switch Lite (Tegra X1 / X1+) exposes 3 application Cortex-A57 cores
// (core 3 is reserved by Horizon OS). Bounding software workers to 3 prevents
// oversubscription and preserves scheduler headroom for network, audio, and
// Deko3D presentation.
inline constexpr int kSwitchMaxSoftwareDecoderThreads = 3;
inline constexpr int kDesktopMaxAv1DecoderThreads = 8;

inline DecoderThreadingPlan resolveDecoderThreadingPlan(
    bool isAv1,
    bool hwDecodeActive,
    int requestedThreads,
    bool supportsSliceThreading,
    bool lowLatencyRequested,
    bool isSwitchPlatform) {
    DecoderThreadingPlan plan{};

    if (hwDecodeActive) {
        plan.threadCount = 1;
        plan.mode = DecoderThreadMode::Single;
        plan.useLowDelay = lowLatencyRequested;
        return plan;
    }

    if (isAv1) {
        plan.mode = DecoderThreadMode::Av1Bounded;
        // Keeping AV_CODEC_FLAG_LOW_DELAY enabled on libdav1d forces
        // max_frame_delay=1 while still utilizing the full internal tile and
        // superblock-row worker thread pool (n_threads) with zero extra
        // frame-buffering latency.
        plan.useLowDelay = lowLatencyRequested;
        if (isSwitchPlatform) {
            if (requestedThreads <= 0) {
                plan.threadCount = kSwitchMaxSoftwareDecoderThreads;
            } else if (requestedThreads == 1) {
                plan.threadCount = 1;
            } else {
                plan.threadCount = std::clamp(
                    requestedThreads, 2, kSwitchMaxSoftwareDecoderThreads);
            }
            plan.disableAv1FilmGrain = true;
        } else {
            if (requestedThreads <= 0) {
                plan.threadCount = 0; // Let libdav1d auto-detect logical cores
            } else {
                plan.threadCount =
                    std::clamp(requestedThreads, 1, kDesktopMaxAv1DecoderThreads);
            }
        }
        return plan;
    }

    if (supportsSliceThreading && requestedThreads > 1) {
        plan.mode = DecoderThreadMode::Slice;
        plan.threadCount = isSwitchPlatform
            ? std::clamp(requestedThreads, 2, kSwitchMaxSoftwareDecoderThreads)
            : requestedThreads;
        plan.useLowDelay = false;
        return plan;
    }

    plan.threadCount = 1;
    plan.mode = DecoderThreadMode::Single;
    plan.useLowDelay = lowLatencyRequested;
    return plan;
}

} // namespace artemis::streaming
