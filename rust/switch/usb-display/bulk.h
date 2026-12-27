#pragma once
#include <stdbool.h>
#include <stdint.h>
#include <string.h>

enum { BULK_OUT = 0x01, BULK_IN = 0x81, PING_SIZE = 32,
       LOAD_SIZE = 16384, LOAD_MAX = 131072 };

// Class FF/42/01 is Android's ADB class. Windows 10 and later load their own
// WinUSB driver for it without a driver tool. We do not speak ADB. usb:ds never
// delivered the Microsoft OS descriptor request in testing. See usb-bulk/README.md.
// One vendor-specific interface, only alternate 0. The subclass/protocol
// pair also distinguishes this probe from other users of the private PID.
static inline size_t bulk_descriptors(uint8_t *dst, unsigned packet) {
    const uint8_t iface[] = {9, 4, 0, 0, 2, 0xff, 0x42, 1, 0};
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

// The receive size a diagnostic host asks for, or zero.
static inline uint32_t bulk_size(const uint8_t *src, size_t len) {
    if (len != PING_SIZE || memcmp(src, "ARIAUSB1", 8)) return 0;
    if (!memcmp(src + 8, "L32K", 4)) return 32768;
    if (!memcmp(src + 8, "L64K", 4)) return 65536;
    if (!memcmp(src + 8, "L128", 4)) return LOAD_MAX;
    return 0;
}

// Answer a diagnostic message. *post is the size of the next receive. A
// receive completes when it is full or on a short packet, so it must equal
// the load size. Everything except a matching load restores the 16 KiB that
// Aria Link frames rely on.
static inline bool bulk_reply(const uint8_t *src, size_t len, uint8_t *dst, uint32_t *post) {
    const uint32_t load = *post, size = bulk_size(src, len);
    *post = size ? size : LOAD_SIZE;
    if (size) {
        memcpy(dst, src, PING_SIZE);
        return true;
    }
    // Negotiate before sending a full receive buffer to an older probe.
    if (len == PING_SIZE && !memcmp(src, "ARIAUSB1CAPS", 12)) {
        memcpy(dst, src, PING_SIZE);
        memcpy(dst + 8, "L16K", 4);
        return true;
    }
    if ((len != PING_SIZE && len != load) || memcmp(src, "ARIAUSB1PING", 12))
        return false;
    if (len == load) *post = load;
    memcpy(dst, src, PING_SIZE);
    dst[9] = 'O';
    return true;
}
