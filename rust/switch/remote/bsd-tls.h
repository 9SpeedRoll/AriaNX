#pragma once
// Arm GNU for Windows emits emutls, whereas devkitPro's libnx/bsd.o owns
// real ELF TLS. Use the same soft thread pointer and local-exec relocations
// as libnx/socket.o. Never create another copy of the BSD result variables.
#include <switch/services/bsd.h>
extern void *__aarch64_read_tp(void);

#define BSD_SLOT(name, type)                                                \
    static inline type *remote_##name(void) {                               \
        type *slot;                                                         \
        __asm__("add %0, %1, #:tprel_hi12:" #name "\n\t"                    \
                "add %0, %0, #:tprel_lo12_nc:" #name                        \
                : "=r"(slot) : "r"(__aarch64_read_tp()));                   \
        return slot;                                                        \
    }

BSD_SLOT(g_bsdResult, Result)
BSD_SLOT(g_bsdErrno, int)
#undef BSD_SLOT
#define g_bsdResult (*remote_g_bsdResult())
#define g_bsdErrno (*remote_g_bsdErrno())
