// Desktop-only stand-in for the libnx kernel mutex inside native/decoder.c.
// tests/transfer.c includes this first (via -Itests) so it can observe the
// lock state. The real Switch build uses devkitPro's switch/kernel/mutex.h.
#pragma once
#include <assert.h>
#include <stdbool.h>

typedef struct {
    bool held;
} Mutex;

static bool codec_locked;
static unsigned codec_locks;
static inline void mutexLock(Mutex *m) {
    assert(!m->held && !codec_locked);
    m->held = codec_locked = true;
    ++codec_locks;
}
static inline void mutexUnlock(Mutex *m) {
    assert(m->held && codec_locked);
    m->held = codec_locked = false;
}
