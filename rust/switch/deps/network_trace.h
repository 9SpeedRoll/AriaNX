// Included once by RtpVideoQueue.c. The video receive thread is the sole
// producer (including synchronous depacketization). The menu owns the reader.
// Never reset the cursors across captures: a final in-flight row may arrive
// after cancellation. The capture id makes it harmless on the next drain.
#pragma once
#include <stdint.h>
#include <stdatomic.h>
#include <string.h>

#ifdef __SWITCH__
#include <switch/arm/counter.h>
static inline uint64_t netUs(uint64_t ticks) { return armTicksToNs(ticks) / 1000; }
#else
// Host fixtures supply microseconds directly.
static inline uint64_t netUs(uint64_t ticks) { return ticks; }
#endif

// Preserve the original nine columns. Keep this order in sync with
// client/src/controls/network.rs. No on-wire protocol fields change.
enum {
    NET_RING = 256,
    NET_CALL_US_FIRST = 9, NET_CALL_US_LAST, NET_CALLS, NET_TIMEOUTS,
    NET_PEAK_US, NET_PACKET_SIZE, NET_INBOX, NET_FIELDS
};
typedef struct {
    uint32_t session;
    uint64_t fields[NET_FIELDS];
} AriaNetworkFrame;
static AriaNetworkFrame netRing[NET_RING], netFrame;
_Atomic uint32_t ariaNetworkSession;
static _Atomic uint32_t netRead, netWrite;
static _Atomic uint64_t netLost; // high half is the session
static uint32_t netSerial;

// These counters and netFrame belong to the video receive thread alone.
// Snapshot cumulative read time on both sides of a frame. This also covers
// the wait for the first packet, which can start before we know its frame ID.
static uint64_t netReadTicks, netPeakTicks;
static unsigned netPacketSize, netInbox;

void ariaNetworkSource(unsigned packetSize, int inbox) {
    netFrame.session = 0;
    netReadTicks = 0;
    netPacketSize = packetSize;
    netInbox = inbox != 0;
}

void ariaNetworkRead(uint64_t ticks, int bytes) {
    netReadTicks += ticks;
    if (!netFrame.session) return;
    ++netFrame.fields[NET_CALLS];
    if (!bytes) ++netFrame.fields[NET_TIMEOUTS];
    if (ticks > netPeakTicks) netPeakTicks = ticks;
}

// Reject a mismatched row layout before the Rust reader lends us storage.
uint32_t ariaNetworkStartV2(uint32_t fields) {
    if (fields != NET_FIELDS) return 0;
    if (!++netSerial) ++netSerial;
    atomic_store(&netRead, atomic_load(&netWrite));
    atomic_store(&netLost, (uint64_t)netSerial << 32);
    atomic_store(&ariaNetworkSession, netSerial);
    return netSerial;
}

uint32_t ariaNetworkDrain(uint32_t id, uint64_t *out, uint32_t capacity,
                          uint32_t *lost, uint32_t stop) {
    if (stop) atomic_compare_exchange_strong(&ariaNetworkSession, &(uint32_t){id}, 0);
    uint32_t r = atomic_load(&netRead), end = atomic_load_explicit(&netWrite, memory_order_acquire);
    uint32_t n = 0;
    while (r != end) {
        AriaNetworkFrame *row = &netRing[r++ % NET_RING];
        if (row->session != id) continue;
        if (n == capacity) { ++*lost; continue; }
        memcpy(out + NET_FIELDS * n++, row->fields, sizeof(row->fields));
    }
    atomic_store_explicit(&netRead, r, memory_order_release);
    if (stop) *lost += (uint32_t)atomic_load(&netLost);
    return n;
}

static void netBegin(uint32_t frame, uint64_t first) {
    netFrame.session = atomic_load_explicit(&ariaNetworkSession, memory_order_acquire);
    if (!netFrame.session) return;
    memset(netFrame.fields, 0, sizeof(netFrame.fields));
    netFrame.fields[0] = frame;
    netFrame.fields[3] = first;
    netFrame.fields[NET_CALL_US_FIRST] = netUs(netReadTicks);
    netFrame.fields[NET_PACKET_SIZE] = netPacketSize;
    netFrame.fields[NET_INBOX] = netInbox;
    netPeakTicks = 0;
}

static void netBlock(unsigned expected, unsigned received, uint64_t last, uint64_t recovery) {
    netFrame.fields[4] = last;
    netFrame.fields[6] += expected;
    netFrame.fields[7] += expected > received ? expected - received : 0;
    netFrame.fields[8] += recovery;
    netFrame.fields[NET_CALL_US_LAST] = netUs(netReadTicks);
    netFrame.fields[NET_PEAK_US] = netUs(netPeakTicks);
}

void ariaNetworkAssembled(uint32_t frame, uint32_t rtp, uint16_t host, uint64_t assembled) {
    uint32_t id = netFrame.session;
    if (!id || netFrame.fields[0] != frame || !netFrame.fields[4]) return;
    netFrame.session = 0;
    if (id != atomic_load_explicit(&ariaNetworkSession, memory_order_acquire)) return;
    uint32_t w = atomic_load_explicit(&netWrite, memory_order_relaxed);
    if (w - atomic_load_explicit(&netRead, memory_order_acquire) >= NET_RING) {
        uint64_t lost = atomic_load(&netLost);
        if ((lost >> 32) == id) atomic_compare_exchange_strong(&netLost, &lost, lost + 1);
        return;
    }
    netFrame.fields[1] = rtp;
    netFrame.fields[2] = host * 100ULL;
    netFrame.fields[5] = assembled;
    netRing[w % NET_RING] = netFrame;
    netRing[w % NET_RING].session = id;
    atomic_store_explicit(&netWrite, w + 1, memory_order_release);
}
