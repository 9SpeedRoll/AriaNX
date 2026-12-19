#include <stdint.h>

// The patched SDK maps negotiated ports only for an active NetBird proxy
// on 127.0.0.1. Direct connections and mirrored WireGuard listeners retain
// the host's advertised port. A Rust session mapper takes link precedence.
extern uint16_t netbird_proxy_udp_port(const char *address, uint16_t local,
                                       uint16_t remote);

uint16_t artemis_proxy_udp_port(const char *address, uint16_t local, uint16_t remote) {
    return netbird_proxy_udp_port(address, local, remote);
}
