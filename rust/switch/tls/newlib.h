// Include once from the libnx entry point. Rust std itself uses getrandom
// for hash seeds and sysconf for thread stack alignment on Horizon.
#pragma once
#include <errno.h>
#include <stdbool.h>
#include <stdint.h>
#include <sys/types.h>
#include <unistd.h>

extern bool artemis_csrng(uint8_t *dest, size_t len);

ssize_t getrandom(void *dest, size_t len, unsigned int flags) {
    if (flags != 0 || len > SIZE_MAX / 2) {
        errno = EINVAL;
        return -1;
    }
    if (len && !artemis_csrng(dest, len)) {
        errno = EIO;
        return -1;
    }
    return (ssize_t)len;
}

long sysconf(int name) {
    if (name == _SC_PAGESIZE)
        return 0x1000;
    errno = EINVAL;
    return -1;
}
