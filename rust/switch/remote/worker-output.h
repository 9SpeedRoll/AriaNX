// Forced into the standalone lwIP and NetBird worker C sources only.
// libnx leaves stdout's drawing callback installed after consoleExit(), even
// while the browser or video renderer owns the window. These progress messages
// and flushes must never reach it. Preserve file I/O, stderr and assertions.
#pragma once
#include <stdio.h>
#ifdef __SWITCH__
#include <switch/runtime/devices/console.h>
#endif

static inline int artemis_worker_status(const char *format, ...) {
    (void)format;
    return 0;
}

#define printf artemis_worker_status
#define consoleUpdate(console) ((void)(console))
