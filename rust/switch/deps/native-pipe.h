#pragma once
#include <stdint.h>
#include <stddef.h>
#include <netinet/in.h>
#include <arpa/inet.h>

// Optional hooks are linked only with built-in Tailscale. One Moonlight
// session owns its endpoints until its ping and receiver threads join.
extern void* ariaPipeOpen(uint16_t, uint8_t) __attribute__((weak));
extern int ariaPipeSend(const void*, const void*, size_t) __attribute__((weak));
extern int ariaPipeWait(const void*, uint32_t) __attribute__((weak));
extern int ariaInboxRead(const void*, char*, int, int) __attribute__((weak));
extern void ariaInboxClose(const void*) __attribute__((weak));

enum { ARIA_VIDEO = 1, ARIA_AUDIO = 2, ARIA_CONTROL = 3 };

static inline void* ariaAttach(const struct sockaddr_storage* addr, uint16_t port, uint8_t kind) {
    if (!ariaPipeOpen || !ariaPipeSend || !ariaPipeWait || !ariaInboxRead || !ariaInboxClose ||
        addr->ss_family != AF_INET ||
        ((const struct sockaddr_in*)addr)->sin_addr.s_addr != htonl(INADDR_LOOPBACK))
        return NULL;
    return ariaPipeOpen(port, kind);
}
