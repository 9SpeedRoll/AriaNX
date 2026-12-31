// Rubylight v1, client/protocol/core/src/control.rs (v8.1.6).
// Reports arrive asynchronously, often after the picture was presented.
// Cover the 600-picture HUD window with a power-of-two frame index.
#pragma once
enum { HOST_TIMING_SLOTS = 1024 };
static _Atomic uint64_t hostTiming[HOST_TIMING_SLOTS];
static _Atomic bool timingEnabled;
static bool timingRequested;

static void timingBegin(bool enabled) {
    timingRequested = false;
    for (unsigned i = 0; i < HOST_TIMING_SLOTS; ++i)
        atomic_store_explicit(&hostTiming[i], 0, memory_order_relaxed);
    atomic_store(&timingEnabled, enabled);
}

bool ArtemisHostTimingEnabled(void) {
    return atomic_load(&timingEnabled);
}

static void timingFlush(void) {
    if (!timingEnabled || timingRequested) return;
    // v1, reports enabled, no request to change slower-game cadence.
    static const uint8_t request[] = {1, 1, 0, 0};
    timingRequested = sendMessageEnet(0x5536, sizeof(request), request, CTRL_CHANNEL_GENERIC,
                                      ENET_PACKET_FLAG_RELIABLE, true);
}

static uint32_t timingWord(const uint8_t* p) {
    return p[0] | (uint32_t)p[1] << 8 | (uint32_t)p[2] << 16 | (uint32_t)p[3] << 24;
}

static void timingReceive(const uint8_t* payload, int length) {
    if (!timingEnabled || length < 4 || length > 644 || payload[0] != 1) return;
    unsigned count = payload[1];
    if (!count || count > 32 || length < 4 + (int)count * 20) return;
    // Extended reports append a separate block after all v1 records.
    // Validate the whole base report before publishing any record.
    for (unsigned i = 0; i < count; ++i) {
        const uint8_t* p = payload + 4 + 20 * i;
        if ((uint64_t)timingWord(p + 8) + timingWord(p + 12) + timingWord(p + 16) > timingWord(p + 4))
            return;
    }
    for (unsigned i = 0; i < count; ++i) {
        const uint8_t* p = payload + 4 + 20 * i;
        uint32_t frame = timingWord(p);
        // host_us ends at the last send. The HUD already counts the first
        // to last packet interval, so include only time before the first send.
        uint32_t us = timingWord(p + 4) - timingWord(p + 16);
        if (us && us != UINT32_MAX)
            atomic_store_explicit(&hostTiming[frame % HOST_TIMING_SLOTS], ((uint64_t)frame << 32) | us,
                                  memory_order_relaxed);
    }
}

uint32_t ArtemisHostPreSendUs(uint32_t frame) {
    uint64_t pair = atomic_load_explicit(&hostTiming[frame % HOST_TIMING_SLOTS], memory_order_relaxed);
    return (pair >> 32) == frame ? (uint32_t)pair : 0;
}
