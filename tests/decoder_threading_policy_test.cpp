#include "DecoderThreadingPolicy.hpp"

#include <cstdlib>
#include <iostream>

using artemis::streaming::DecoderThreadMode;
using artemis::streaming::kSwitchMaxSoftwareDecoderThreads;
using artemis::streaming::resolveDecoderThreadingPlan;

namespace {

void check(bool condition, const char* message) {
    if (!condition) {
        std::cerr << "decoder_threading_policy_test failed: " << message << '\n';
        std::exit(EXIT_FAILURE);
    }
}

} // namespace

int main() {
    // Switch NVTEGRA hardware H.264/HEVC stays single-threaded with low_delay.
    {
        const auto plan = resolveDecoderThreadingPlan(
            /*isAv1=*/false, /*hwDecodeActive=*/true, /*requestedThreads=*/4,
            /*supportsSliceThreading=*/true, /*lowLatencyRequested=*/true,
            /*isSwitchPlatform=*/true);
        check(plan.threadCount == 1, "HW decode must stay single-threaded");
        check(plan.mode == DecoderThreadMode::Single, "HW decode must use Single mode");
        check(plan.useLowDelay, "HW decode must preserve low_delay");
        check(!plan.disableAv1FilmGrain, "HW H264/HEVC must not set AV1 film grain flag");
    }

    // Switch AV1 (libdav1d): Auto (0) -> 3 threads (3 Cortex-A57 app cores),
    // low_delay ON (forces max_frame_delay=1), film grain disabled.
    {
        const auto plan = resolveDecoderThreadingPlan(
            /*isAv1=*/true, /*hwDecodeActive=*/false, /*requestedThreads=*/0,
            /*supportsSliceThreading=*/false, /*lowLatencyRequested=*/true,
            /*isSwitchPlatform=*/true);
        check(plan.mode == DecoderThreadMode::Av1Bounded, "Switch AV1 must use Av1Bounded");
        check(plan.threadCount == kSwitchMaxSoftwareDecoderThreads,
              "Switch AV1 Auto must pick 3 threads");
        check(plan.useLowDelay, "Switch AV1 must preserve low_delay for max_frame_delay=1");
        check(plan.disableAv1FilmGrain, "Switch AV1 must disable film grain synthesis");
    }

    // Switch AV1 with default Settings::decoder_threads() == 4 must clamp to 3.
    {
        const auto plan = resolveDecoderThreadingPlan(
            /*isAv1=*/true, /*hwDecodeActive=*/false, /*requestedThreads=*/4,
            /*supportsSliceThreading=*/false, /*lowLatencyRequested=*/true,
            /*isSwitchPlatform=*/true);
        check(plan.threadCount == 3, "Switch AV1 must clamp 4 threads down to 3 cores");
        check(plan.useLowDelay, "Switch AV1 clamped threads must keep low_delay");
    }

    // Switch AV1 respects explicit 2 threads and 1 thread.
    {
        const auto plan2 = resolveDecoderThreadingPlan(
            true, false, 2, false, true, true);
        check(plan2.threadCount == 2, "Switch AV1 must honor 2 threads");
        const auto plan1 = resolveDecoderThreadingPlan(
            true, false, 1, false, true, true);
        check(plan1.threadCount == 1, "Switch AV1 must honor 1 thread");
    }

    // Desktop AV1 allows auto (0) or up to 8 bounded threads.
    {
        const auto autoPlan = resolveDecoderThreadingPlan(
            true, false, 0, false, true, false);
        check(autoPlan.threadCount == 0, "Desktop AV1 Auto passes 0 to libdav1d");
        check(!autoPlan.disableAv1FilmGrain, "Desktop AV1 keeps film grain default");
        const auto cappedPlan = resolveDecoderThreadingPlan(
            true, false, 16, false, true, false);
        check(cappedPlan.threadCount == 8, "Desktop AV1 caps threads at 8");
    }

    // Switch software H.264/HEVC slice threading is also bounded to 3 cores.
    {
        const auto plan = resolveDecoderThreadingPlan(
            false, false, 4, true, true, true);
        check(plan.mode == DecoderThreadMode::Slice, "SW H264/HEVC uses slice mode");
        check(plan.threadCount == 3, "Switch SW H264/HEVC caps slice threads at 3");
        check(!plan.useLowDelay, "Slice-threaded H264/HEVC clears low_delay");
    }

    return 0;
}
