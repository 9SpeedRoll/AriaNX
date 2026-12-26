#pragma once
#include <stdbool.h>
#include <stdint.h>
#include <string.h>

enum { BULK_OUT = 0x01, BULK_IN = 0x81, PING_SIZE = 32, LOAD_SIZE = 16384 };

// One vendor-specific interface, only alternate 0. The subclass/protocol
// pair also distinguishes this probe from other users of the private PID.
static inline size_t bulk_descriptors(uint8_t *dst, unsigned packet) {
    const uint8_t iface[] = {9, 4, 0, 0, 2, 0xff, 0x41, 1, 0};
    memcpy(dst, iface, sizeof iface);
    size_t n = sizeof iface;
    for (int i = 0; i < 2; ++i) {
        const uint8_t ep[] = {7, 5, i ? BULK_IN : BULK_OUT, 2,
                              (uint8_t)packet, (uint8_t)(packet >> 8), 0,
                              6, 48, 0, 0, 0, 0};
        size_t len = packet == 1024 ? sizeof ep : 7;
        memcpy(dst + n, ep, len);
        n += len;
    }
    return n;
}

static inline bool bulk_reply(const uint8_t *src, size_t len, uint8_t *dst) {
    // Negotiate before sending a full receive buffer to an older probe.
    if (len == PING_SIZE && !memcmp(src, "ARIAUSB1CAPS", 12)) {
        memcpy(dst, src, PING_SIZE);
        memcpy(dst + 8, "L16K", 4);
        return true;
    }
    if ((len != PING_SIZE && len != LOAD_SIZE) || memcmp(src, "ARIAUSB1PING", 12))
        return false;
    memcpy(dst, src, PING_SIZE);
    dst[9] = 'O';
    return true;
}
