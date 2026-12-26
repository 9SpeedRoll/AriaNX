#pragma once
#include "link.h"
#include <string.h>

// Only re-enumerate in place before bulk/interrupt DMA is active.
// Keep the budget across configurations so repeated bus resets terminate.
static inline bool resume_after_reset(unsigned resets, bool reading, bool notifying) {
    return resets <= 2 && !reading && !notifying;
}

// CDC 1.20, Ethernet and NCM 1.0 functional descriptors. Packet filter only.
// clang-format off
static inline size_t control_descriptors(uint8_t *p, uint8_t mac, bool super) {
    const uint8_t bytes[] = {
        8, 11, 0, 2, 2, 13, 0, 0,                 // IAD, interfaces 0 and 1
        9, 4, 0, 0, 1, 2, 13, 0, 0,               // NCM control
        5, 36, 0, 0x20, 1,                         // CDC header
        5, 36, 6, 0, 1,                            // Union
        13, 36, 15, mac, 0, 0, 0, 0, 0xea, 5, 0, 0, 0, // Ethernet, 1514 bytes
        6, 36, 26, 0, 1, 1,                        // NCM
        7, 5, 0x81, 3, 16, 0, 9,                   // Interrupt IN
        6, 48, 0, 0, 16, 0                         // SuperSpeed companion
    };
    size_t size = sizeof bytes - (super ? 0 : 6);
    memcpy(p, bytes, size);
    return size;
}

static inline size_t data_descriptors(uint8_t *p, unsigned packet) {
    const uint8_t interfaces[] = {
        9, 4, 1, 0, 0, 10, 0, 1, 0, // Idle
        9, 4, 1, 1, 2, 10, 0, 1, 0  // Active
    };
    memcpy(p, interfaces, sizeof interfaces);
    size_t size = sizeof interfaces;
    for (unsigned i = 0; i < 2; i++) {
        const uint8_t ep[] = {
            7, 5, (uint8_t)(i ? 0x82 : 2), 2, (uint8_t)packet, (uint8_t)(packet >> 8), 0,
            6, 48, 0, 0, 0, 0
        };
        size_t len = packet == 1024 ? 13 : 7;
        memcpy(p + size, ep, len);
        size += len;
    }
    return size;
}

static const uint8_t parameters[] = {
    28, 0, 1, 0, // NTB16 only
    0, 64, 0, 0, 4, 0, 0, 0, 4, 0, 0, 0,  // 16 KiB IN, 4-byte alignment
    0, 64, 0, 0, 4, 0, 0, 0, 4, 0, 16, 0  // 16 KiB OUT, up to 16 frames
};
// clang-format on
