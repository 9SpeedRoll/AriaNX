#pragma once

// The caller supplies the deko3d declarations (or their test double).
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>

typedef struct {
    DkMemBlock handle;
    void *storage;
} VideoBlock;

// deko3d aborts if its internal allocation fails. Reserve our own backing
// before asking the SDK to map it, so a large allocation can fail cleanly.
static bool video_block_create(VideoBlock *out, DkDevice device, uint32_t bytes, uint32_t flags) {
    const uint32_t mask = DK_MEMBLOCK_ALIGNMENT - 1;
    if (out->handle || out->storage || !bytes || bytes > UINT32_MAX - mask) return false;
    bytes = (bytes + mask) & ~mask;
    void *storage = aligned_alloc(DK_MEMBLOCK_ALIGNMENT, bytes);
    if (!storage) return false;

    DkMemBlockMaker maker;
    dkMemBlockMakerDefaults(&maker, device, bytes);
    maker.flags = flags;
    maker.storage = storage;
    DkMemBlock handle = dkMemBlockCreate(&maker);
    if (!handle) {
        free(storage);
        return false;
    }
    *out = (VideoBlock){handle, storage};
    return true;
}

static void video_block_destroy(VideoBlock *block) {
    // Drop the NvMap and restore CPU cache attributes before handing pages
    // back to the heap. Only application-owned storage belongs here.
    if (block->handle) dkMemBlockDestroy(block->handle);
    free(block->storage);
    *block = (VideoBlock){0};
}
