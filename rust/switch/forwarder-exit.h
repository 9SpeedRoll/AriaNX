#pragma once
#include <stdbool.h>
#include <stdint.h>
#include <string.h>

// Sphaira reserves 05 for forwarders. A title override also uses the
// Sphaira loader, so its name alone must never select process exit.
static inline bool sphaira_home_forwarder(uint64_t id, const char *loader, size_t size) {
    static const char prefix[] = "sphaira ";
    return (id >> 56) == 0x05 && loader && size >= sizeof(prefix) - 1 &&
           memcmp(loader, prefix, sizeof(prefix) - 1) == 0;
}
