// From this directory, in a VS Developer Prompt:
// cl /nologo /std:c11 /MT /W4 /WX storage-test.c && storage-test.exe
#ifdef NDEBUG
#error This test requires assertions
#endif
#include <assert.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>

enum { DK_MEMBLOCK_ALIGNMENT = 4096, BLOCKS = 8 };
typedef struct {
    bool allocated, mapped;
    size_t bytes;
} Page;
typedef Page *DkMemBlock;
typedef unsigned DkDevice;
typedef struct {
    DkDevice device;
    uint32_t size, flags;
    Page *storage;
} DkMemBlockMaker;

static Page pages[BLOCKS];
static unsigned allocations, mappings, fail_alloc, fail_map;

static void *reserve(size_t alignment, size_t bytes) {
    assert(alignment == DK_MEMBLOCK_ALIGNMENT);
    assert(bytes == DK_MEMBLOCK_ALIGNMENT * 2);
    assert(allocations < BLOCKS);
    Page *p = &pages[allocations++];
    assert(!p->allocated && !p->mapped);
    if (allocations == fail_alloc) return NULL;
    p->allocated = true;
    p->bytes = bytes;
    return p;
}

static void release(void *storage) {
    Page *p = storage;
    if (!p) return;
    assert(p->allocated && !p->mapped);
    p->allocated = false;
}

static void dkMemBlockMakerDefaults(DkMemBlockMaker *m, DkDevice device, uint32_t size) {
    *m = (DkMemBlockMaker){device, size, 0, NULL};
}

static DkMemBlock dkMemBlockCreate(const DkMemBlockMaker *m) {
    Page *p = m->storage;
    assert(p && p->allocated && !p->mapped);
    assert(m->size == p->bytes && m->device == 1 && m->flags == 42);
    if (++mappings == fail_map) return NULL;
    p->mapped = true;
    return p;
}

static void dkMemBlockDestroy(DkMemBlock p) {
    assert(p->allocated && p->mapped);
    p->mapped = false;
}

#define aligned_alloc reserve
#define free release
#include "storage.h"
#undef free
#undef aligned_alloc

// The renderer requests four command/data blocks, two NV12 planes and
// two presentation images. Exercise partial setup and immediate reopen.
static void cycle(unsigned heap_failure, unsigned sdk_failure) {
    VideoBlock blocks[BLOCKS] = {0};
    fail_alloc = heap_failure;
    fail_map = sdk_failure;
    allocations = mappings = 0;
    unsigned count = 0;
    for (; count < BLOCKS; ++count) {
        if (!video_block_create(&blocks[count], 1, DK_MEMBLOCK_ALIGNMENT + 1, 42)) break;
        assert(!video_block_create(&blocks[count], 1, DK_MEMBLOCK_ALIGNMENT, 42));
    }
    const unsigned failure = heap_failure ? heap_failure : sdk_failure;
    assert(count == (failure ? failure - 1 : BLOCKS));
    assert(allocations == (failure ? failure : BLOCKS));
    assert(mappings == allocations - (heap_failure ? 1 : 0));
    for (unsigned i = 0; i < BLOCKS; ++i) {
        if (i >= count) assert(!blocks[i].handle && !blocks[i].storage);
        video_block_destroy(&blocks[i]);
        video_block_destroy(&blocks[i]);
        assert(!pages[i].allocated && !pages[i].mapped);
    }
}

int main(void) {
    VideoBlock empty = {0};
    assert(!video_block_create(&empty, 1, 0, 42));
    assert(!video_block_create(&empty, 1, UINT32_MAX, 42));
    assert(!allocations && !mappings);
    for (unsigned i = 1; i <= BLOCKS; ++i) {
        cycle(i, 0);
        cycle(0, 0);
        cycle(0, i);
        cycle(0, 0);
    }
    return 0;
}
