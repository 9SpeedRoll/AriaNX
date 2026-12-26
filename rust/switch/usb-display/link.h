#pragma once
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

enum { NTB_SIZE = 16384, FRAME_SIZE = 1514 };
typedef struct {
    uint8_t peer[6];
    uint64_t lease_until;
    uint16_t candidate_port; // Always .2, never a pairing decision.
} Link;

void expire_link(Link *link, uint64_t seconds);
size_t reply_frame(Link *link, uint64_t seconds, const uint8_t *frame, size_t length,
                   uint8_t *reply);
typedef bool (*FrameHandler)(const uint8_t *, size_t);
bool read_ntb(const uint8_t *block, size_t length, FrameHandler handle);
size_t write_ntb(uint8_t *block, size_t length, uint16_t sequence);
