// Desktop-only stand-in for the libnx kernel mutex inside native/decoder.c.
// tests/transfer.c includes this first (via -Itests) so it can observe the
// lock state. The real Switch build uses devkitPro's switch/kernel/mutex.h.
#pragma once
#include <stdbool.h>

typedef struct {
    bool held;
} Mutex;

static bool codec_locked;
#define mutexLock(m) ((m)->held = true, (codec_locked = true))
#define mutexUnlock(m) ((m)->held = false, (codec_locked = false))