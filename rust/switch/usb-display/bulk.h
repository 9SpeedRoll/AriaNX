#pragma once
#include <stdbool.h>
#include <stdint.h>
#include <string.h>

enum { BULK_OUT = 0x01, BULK_IN = 0x81, PING_SIZE = 32,
       LOAD_SIZE = 16384, LOAD_MAX = 131072 };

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

// Microsoft OS 2.0 descriptors ask Windows to load its own WinUSB driver, which
// avoids a driver tool. Keep the interface GUID stable. Windows stores it
// and Aria Link opens the device through it.
// https://learn.microsoft.com/windows-hardware/drivers/usbcon/microsoft-os-2-0-descriptors-specification
enum { WINUSB_REQUEST = 0x41, WINUSB_INDEX = 7, WINUSB_SIZE = 162, BOS_BASIC = 22, BOS_SIZE = 50 };
#define WINUSB_GUID "{948E8AA1-090B-495C-BFDB-E0832EACF50D}"

// Pass winusb=false for the plain USB 2/3 capabilities of earlier builds.
static inline size_t bulk_bos(uint8_t *dst, bool winusb) {
    static const uint8_t bos[BOS_SIZE] = {
        5, 15, BOS_SIZE, 0, 3,
        7, 16, 2, 2, 0, 0, 0,
        10, 16, 3, 0, 14, 0, 1, 10, 0, 0,
        // D8DD60DF-4589-4CC7-9CD2-659D9E648A9F, Windows 8.1 or later
        28, 16, 5, 0, 0xdf, 0x60, 0xdd, 0xd8, 0x89, 0x45, 0xc7, 0x4c,
        0x9c, 0xd2, 0x65, 0x9d, 0x9e, 0x64, 0x8a, 0x9f,
        0, 0, 3, 6, WINUSB_SIZE, 0, WINUSB_REQUEST, 0};
    size_t n = winusb ? BOS_SIZE : BOS_BASIC;
    memcpy(dst, bos, n);
    dst[2] = (uint8_t)n;
    dst[4] = winusb ? 3 : 2;
    return n;
}

static inline size_t winusb_utf16(uint8_t *dst, const char *text) {
    size_t n = 0;
    do {
        dst[n++] = (uint8_t)*text;
        dst[n++] = 0;
    } while (*text++);
    return n;
}

static inline size_t winusb_descriptors(uint8_t *dst) {
    static const uint8_t head[] = {
        10, 0, 0, 0, 0, 0, 3, 6, WINUSB_SIZE, 0,
        20, 0, 3, 0, 'W', 'I', 'N', 'U', 'S', 'B', 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        // One REG_MULTI_SZ property with a 42-byte name and an 80-byte value.
        132, 0, 4, 0, 7, 0, 42, 0};
    memcpy(dst, head, sizeof head);
    size_t n = sizeof head;
    n += winusb_utf16(dst + n, "DeviceInterfaceGUIDs");
    dst[n++] = 80;
    dst[n++] = 0;
    n += winusb_utf16(dst + n, WINUSB_GUID);
    dst[n++] = 0;
    dst[n++] = 0;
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
