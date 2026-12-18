#pragma once

#include "Singleton.hpp"
#include <atomic>
#include <chrono>
#include <cmath>
#include <condition_variable>
#include <deque>
#include <functional>
#include <optional>
#include "Settings.hpp"
#include <mutex>
#include <queue>

extern "C" {
#include <libavcodec/avcodec.h>
}

// Shared frame-storage entry for both pacing paths.
// The legacy path writes a zero-initialised timeEstimate and never reads it.
// Low-latency mode keeps the old deadline for comparison in diagnostics only.
struct TimedFrame {
    std::chrono::steady_clock::time_point timeEstimate{};
    std::chrono::steady_clock::time_point networkComplete{};
    std::chrono::steady_clock::time_point decodeDone{};
    std::chrono::steady_clock::time_point queued{};
    AVFrame* frame = nullptr;
};

class AVFrameQueue {
public:
    explicit AVFrameQueue();
    ~AVFrameQueue();

    bool push(AVFrame* item, TimedFrame timing = {});
    bool pushTransferred(AVFrame* item, TimedFrame timing = {});
    AVFrame* pop(bool* consumed = nullptr);
    AVFrame* acquireWriteFrame();
    void recycleWriteFrame(AVFrame*& frame);

    // The new lowLatency parameter selects the pacing path at configure time.
    // Defaults to false so all existing call-sites stay compatible.
    void configure(size_t queueLimit, int streamFps,
                   bool transferOwnershipEnabled,
                   bool lowLatency = false,
                   bool jitterBuffer = false,
                   bool decodeGraceWait = false);
    void setLowLatencyOptions(bool jitterBufferEnabled,
                              bool decodeGraceWaitEnabled);
    void beginDecode();
    void endDecode();

    static size_t capacityFor(size_t configuredQueueSize);

    // --- Stats getters (all existing names preserved) ---
    [[nodiscard]] size_t size() const;
    // Cumulative per queue. One recovery per run of empty draws, even across log ticks.
    struct MissTiming {
        using Time = std::chrono::steady_clock::time_point;
        Time first{}, last{};
        size_t within2 = 0, within5 = 0, later = 0;
        size_t assembled = 0, decoded = 0;
        double longestMs = 0;

        void miss(Time now) {
            if (first == Time{}) first = now;
            last = now;
        }
        void recover(const TimedFrame& frame) {
            if (first == Time{}) return;
            const auto delay = frame.queued - last;
            if (delay <= std::chrono::milliseconds(2)) ++within2;
            else if (delay <= std::chrono::milliseconds(5)) ++within5;
            else ++later;
            if (frame.networkComplete != Time{} && frame.networkComplete <= last) ++assembled;
            if (frame.decodeDone != Time{} && frame.decodeDone <= last) ++decoded;
            const double span = std::chrono::duration<double, std::milli>(frame.queued - first).count();
            if (span > longestMs) longestMs = span;
            first = last = {};
        }
    };
    struct QueueStats {
        size_t depth, dropped, overflow, skipped, empty, holds;
        double jitterMs;
        MissTiming misses;
    };
    [[nodiscard]] QueueStats diagnosticStats() const {
        std::lock_guard lock(m_mutex);
        return {queue.size(), framesDroppedStat, overflowDropStat, pacingSkipStat,
                emptyQueueStat, scheduledHoldStat, ll_jitterNs / 1.0e6, misses};
    }
    [[nodiscard]] size_t targetDepth() const;
    [[nodiscard]] size_t capacity() const;
    [[nodiscard]] size_t getFakeFrameUsage() const;
    [[nodiscard]] size_t getFramesDropStat() const;
    [[nodiscard]] size_t getEmptyQueueStat() const;
    [[nodiscard]] size_t getRebufferHoldStat() const;
    [[nodiscard]] size_t getOverflowDropStat() const;
    [[nodiscard]] size_t getPacingSkipStat() const;
    [[nodiscard]] size_t getScheduledHoldStat() const;
    [[nodiscard]] size_t getMaxPushBurstStat() const;
    [[nodiscard]] size_t getLocalClockPacedFrameStat() const;
    [[nodiscard]] size_t getPlayoutResyncStat() const;
    [[nodiscard]] double getEstimatedSourceFps() const;
    // Low-latency jitter estimate in milliseconds (0 when legacy path is active).
    [[nodiscard]] double getJitterMs() const;
    // Monotonic counter incremented each time pop() advances to a newly decoded frame.
    [[nodiscard]] uint64_t getConsumedFrameSequence() const;

    // Feed measured present cost into the adaptive low-latency gate.
    void updatePresentCostMs(double renderP95Ms, double gpuSubmitP95Ms,
                             bool haveSamples);

    void cleanup();

private:
    friend class AVFrameHolder;

    // Frame pool helpers
    AVFrame* acquireFrameLocked();
    void returnUnreffedFrames(AVFrame** frames, size_t count,
                              uint64_t expectedGeneration);

    // Shared push helper (no copy, caller transfers ownership of item)
    bool pushTransferredLocked(AVFrame* item, AVFrame** overflowFrames,
                               size_t& overflowCount, size_t overflowCap, TimedFrame timing);
    void waitForDecodeGraceLocked(std::unique_lock<std::mutex>& lock,
                                  std::chrono::steady_clock::time_point now);

    // Legacy arrival-rate estimator
    void recordArrivalLocked(std::chrono::steady_clock::time_point now);
    void resetArrivalRateEstimatorLocked();
    void trimToPlayoutWindowLocked();

    // Low-latency alpha-beta filter
    void updateLLFilterLocked(std::chrono::steady_clock::time_point now,
                               std::chrono::steady_clock::time_point& outNextEstimate);
    void resetLLFilterLocked();

    // ---- Queue storage (both paths share this deque) ----
    std::deque<TimedFrame> queue;
    std::queue<AVFrame*>   freeQueue;
    AVFrame*               bufferFrame = nullptr;

    // ---- Configuration ----
    size_t limit               = 0;
    size_t targetBufferedFrames = 0;
    int    streamFps           = 0;
    bool   transferOwnership   = false;
    bool   lowLatency          = false;
    bool   jitterBuffer        = false;
    bool   decodeGraceWait     = false;
    bool   stopping            = false;

    // ---- Legacy pacing state ----
    std::chrono::nanoseconds              adaptiveFrameInterval{0};
    std::chrono::steady_clock::time_point lastDraw{};
    std::chrono::nanoseconds              averageDrawInterval{0};
    std::chrono::steady_clock::time_point arrivalWindowStart{};
    std::chrono::steady_clock::time_point lastArrival{};
    size_t arrivalWindowFrames  = 0;
    size_t arrivalRateSamples   = 0;
    double estimatedSourceFps   = 0.0;
    double frameCredit          = 0.0;
    bool   drawClockStarted     = false;
    bool   arrivalClockStarted  = false;
    bool   startupBuffering     = true;
    bool   playoutResyncNeeded  = true;

    // ---- Low-latency alpha-beta filter state ----
    bool   ll_firstArrival       = true;
    double ll_smoothedIntervalNs = 0.0;   // filtered inter-frame interval (ns)
    double ll_intervalVelocityNs = 0.0;   // rate-of-change term
    double ll_jitterNs           = 0.0;   // EMA of absolute prediction error (ns)
    std::chrono::steady_clock::time_point ll_lastArrival{};
    std::chrono::steady_clock::time_point ll_lastDeadline{};

    // Adaptive present-cost samples (from renderer telemetry).
    double ll_renderP95Ms = 0.0;
    double ll_gpuSubmitP95Ms = 0.0;
    bool   ll_havePresentCost = false;

    mutable std::mutex m_mutex;
    std::condition_variable m_cv;
    std::atomic<uint32_t> m_decodeInFlight{0};
    std::atomic<uint32_t> m_waiters{0};

    // ---- Statistics ----
    size_t fakeFrameUsedStat       = 0;
    size_t framesDroppedStat       = 0;
    size_t emptyQueueStat          = 0;
    size_t rebufferHoldStat        = 0;
    size_t overflowDropStat        = 0;
    size_t pacingSkipStat          = 0;
    size_t scheduledHoldStat       = 0;
    size_t pushesSincePop          = 0;
    MissTiming misses{};
    size_t maxPushBurstStat        = 0;
    size_t localClockPacedFrameStat = 0;
    size_t playoutResyncStat       = 0;
    uint64_t consumedFrameSeq      = 0;
    uint64_t poolGeneration        = 0;
};

class AVFrameHolder : public Singleton<AVFrameHolder> {
  public:
    void push(AVFrame* frame, TimedFrame timing = {}) {
        m_frame_queue.push(frame, timing);
    }

    void pushTransferred(AVFrame* frame, TimedFrame timing = {}) {
        m_frame_queue.pushTransferred(frame, timing);
    }

    void get(const std::function<void(AVFrame*)>& fn) {
        auto frame = m_frame_queue.pop();
        if (frame) {
            fn(frame);
        }
    }

    AVFrame* acquireWriteFrame() {
        return m_frame_queue.acquireWriteFrame();
    }

    void recycleWriteFrame(AVFrame*& frame) {
        m_frame_queue.recycleWriteFrame(frame);
    }

    void prepare(int streamFps, bool transferOwnership = false) {
        m_frame_queue.configure(Settings::instance().frames_queue_size(),
                                streamFps, transferOwnership,
                                Settings::instance().low_latency_pacing(),
                                Settings::instance().low_latency_jitter_buffer(),
                                Settings::instance().decode_grace_wait());
    }

    void setLowLatencyOptions(bool jitterBuffer, bool decodeGraceWait) {
        m_frame_queue.setLowLatencyOptions(jitterBuffer, decodeGraceWait);
    }

    void beginDecode() { m_frame_queue.beginDecode(); }
    void endDecode() { m_frame_queue.endDecode(); }

    void cleanup() {
        m_frame_queue.cleanup();
    }

    [[nodiscard]] size_t getFakeFrameStat() const { return m_frame_queue.getFakeFrameUsage(); }
    [[nodiscard]] size_t getFrameDropStat() const { return m_frame_queue.getFramesDropStat(); }
    [[nodiscard]] size_t getFrameQueueSize() const { return m_frame_queue.size(); }
    [[nodiscard]] auto diagnosticStats() const { return m_frame_queue.diagnosticStats(); }
    [[nodiscard]] size_t getFrameQueueTargetDepth() const { return m_frame_queue.targetDepth(); }
    [[nodiscard]] size_t getFrameQueueCapacity() const { return m_frame_queue.capacity(); }
    [[nodiscard]] size_t getFrameQueueEmptyStat() const { return m_frame_queue.getEmptyQueueStat(); }
    [[nodiscard]] size_t getFrameQueueRebufferHoldStat() const { return m_frame_queue.getRebufferHoldStat(); }
    [[nodiscard]] size_t getFrameQueueOverflowDropStat() const { return m_frame_queue.getOverflowDropStat(); }
    [[nodiscard]] size_t getFrameQueuePacingSkipStat() const { return m_frame_queue.getPacingSkipStat(); }
    [[nodiscard]] size_t getFrameQueueScheduledHoldStat() const { return m_frame_queue.getScheduledHoldStat(); }
    [[nodiscard]] size_t getFrameQueueMaxPushBurstStat() const { return m_frame_queue.getMaxPushBurstStat(); }
    [[nodiscard]] size_t getFrameQueueLocalClockPacedFrameStat() const { return m_frame_queue.getLocalClockPacedFrameStat(); }
    [[nodiscard]] size_t getFrameQueuePlayoutResyncStat() const { return m_frame_queue.getPlayoutResyncStat(); }
    [[nodiscard]] double getFrameQueueEstimatedSourceFps() const { return m_frame_queue.getEstimatedSourceFps(); }
    [[nodiscard]] double getFrameQueueJitterMs() const { return m_frame_queue.getJitterMs(); }
    [[nodiscard]] uint64_t getConsumedFrameSequence() const { return m_frame_queue.getConsumedFrameSequence(); }

    void updatePresentCostMs(double renderP95Ms, double gpuSubmitP95Ms,
                             bool haveSamples) {
        m_frame_queue.updatePresentCostMs(renderP95Ms, gpuSubmitP95Ms,
                                          haveSamples);
    }

  private:
    AVFrameQueue m_frame_queue;
};
