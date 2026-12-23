// Included once by RtpVideoQueue.c. The video receive thread is the sole
// producer (including synchronous depacketization). The menu owns the reader.
// Never reset the cursors across captures: a final in-flight row may arrive
// after cancellation. The capture id makes it harmless on the next drain.
#pragma once
#include <stdint.h>
#include <stdatomic.h>
#include <string.h>

enum { NET_RING = 256, NET_FIELDS = 9 };
typedef struct {
    uint32_t session;
    uint64_t fields[NET_FIELDS];
} AriaNetworkFrame;
static AriaNetworkFrame netRing[NET_RING], netFrame;
static _Atomic uint32_t netSession, netRead, netWrite;
static _Atomic uint64_t netLost; // high half is the session
static uint32_t netSerial;

uint32_t ariaNetworkStart(void) {
    if (!++netSerial) ++netSerial;
    atomic_store(&netRead, atomic_load(&netWrite));
    atomic_store(&netLost, (uint64_t)netSerial << 32);
    atomic_store(&netSession, netSerial);
    return netSerial;
}

uint32_t ariaNetworkDrain(uint32_t id, uint64_t *out, uint32_t capacity,
                          uint32_t *lost, uint32_t stop) {
    if (stop) atomic_compare_exchange_strong(&netSession, &(uint32_t){id}, 0);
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
    netFrame.session = atomic_load_explicit(&netSession, memory_order_acquire);
    if (!netFrame.session) return;
    memset(netFrame.fields, 0, sizeof(netFrame.fields));
    netFrame.fields[0] = frame;
    netFrame.fields[3] = first;
}

static void netBlock(unsigned expected, unsigned received, uint64_t last, uint64_t recovery) {
    netFrame.fields[4] = last;
    netFrame.fields[6] += expected;
    netFrame.fields[7] += expected > received ? expected - received : 0;
    netFrame.fields[8] += recovery;
}

void ariaNetworkAssembled(uint32_t frame, uint32_t rtp, uint16_t host, uint64_t assembled) {
    uint32_t id = netFrame.session;
    if (!id || netFrame.fields[0] != frame || !netFrame.fields[4]) return;
    netFrame.session = 0;
    if (id != atomic_load_explicit(&netSession, memory_order_acquire)) return;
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
