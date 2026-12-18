#pragma once
#include <atomic>
#include <chrono>
#include <bitset>
#include <Limelight.h>

namespace artemis::latency {
inline std::atomic<unsigned> pushUs{}, popUs{}, cleanups{}, releases{}, keyErrors{};
inline std::atomic<unsigned> early{}, selected{};
inline std::atomic<unsigned> gpuWaitUs{}, gpuWaits{};
inline std::atomic<unsigned> graceWaits{}, graceHits{}, graceWaitUs{};
inline std::atomic<int> lastKeyboardType{-1};
using Clock = std::chrono::steady_clock;
inline void recordLock(std::atomic<unsigned>& peak, Clock::time_point started) {
    const unsigned us = std::chrono::duration_cast<std::chrono::microseconds>(
        Clock::now() - started).count();
    unsigned old = peak.load(std::memory_order_relaxed);
    while (us > old && !peak.compare_exchange_weak(old, us, std::memory_order_relaxed)) {}
}

template <class Wait>
inline void measureGpuWait(Wait wait) {
    const auto start = Clock::now();
    wait();
    recordLock(gpuWaitUs, start);
    ++gpuWaits;
}

// Keyboard events, delayed shortcuts and focus changes run on the UI thread.
inline std::bitset<512> held;
inline int sendKey(short code, char action, char mods) {
    const int result = LiSendKeyboardEvent(code, action, mods);
    if (result != 0) {
        ++keyErrors;
    } else if (code >= 0 && static_cast<size_t>(code) < held.size()) {
        held.set(code, action == KEY_ACTION_DOWN);
    }
    return result;
}

inline bool releaseHeld() {
    ++cleanups;
    for (size_t i = 0; i < held.size(); ++i) {
        if (held.test(i) && sendKey(static_cast<short>(i), KEY_ACTION_UP, 0) == 0)
            ++releases;
    }
    return held.none();
}
}
