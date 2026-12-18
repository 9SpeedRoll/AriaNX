#pragma once

#include <chrono>
#include <concepts>
#include <cstddef>
#include <deque>

namespace artemis::streaming {

// A queued frame has already finished decoding. On the low-latency path
// use the newest available frame at this draw, without predicting a deadline.
// When maxQueued > 1, keep up to (maxQueued - 1) newest extra frames as a
// bounded jitter cushion so a burst does not starve the following draw.
template <class Frame, class DropFrame>
bool prepareImmediateFrame(std::deque<Frame>& queue, DropFrame&& dropFrame,
                           std::size_t maxQueued = 1) {
    const std::size_t keep = maxQueued < 1 ? 1 : maxQueued;
    while (queue.size() > keep) {
        dropFrame(queue.front());
        queue.pop_front();
    }
    return !queue.empty();
}

// Preserve the oldest deadline until a frame can actually be released. Moving
// to the newest frame before checking the gate can continually move that
// deadline forward as new frames arrive, starving presentation.
template <class Frame, class DropFrame>
    requires std::invocable<DropFrame&, Frame&>
bool prepareLatestFrame(std::deque<Frame>& queue,
                        std::chrono::steady_clock::time_point now,
                        std::chrono::nanoseconds lead,
                        std::size_t targetBufferedFrames,
                        DropFrame&& dropFrame) {
    if (queue.empty()) {
        return false;
    }

    const bool backlogged = queue.size() - 1 > targetBufferedFrames;
    if (!backlogged && now < queue.front().timeEstimate - lead) {
        return false;
    }

    // Trim only excess backlog past targetBufferedFrames so a transient burst
    // keeps its jitter cushion instead of draining to empty and starving the
    // very next refresh.
    while (queue.size() - 1 > targetBufferedFrames) {
        dropFrame(queue.front());
        queue.pop_front();
    }
    return true;
}

} // namespace artemis::streaming
