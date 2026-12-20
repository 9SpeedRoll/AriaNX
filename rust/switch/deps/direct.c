// Direct LAN routing for the fork's NetBird-aware common-c patches.
// Returning -2 requests the ordinary UDP/ENet socket path. See NetBirdFastUdp.cpp.
#include <stddef.h>
#include <stdint.h>

#ifndef ARTEMIS_TUNNEL_PORTS
uint16_t artemis_proxy_udp_port(const char *address, uint16_t local, uint16_t remote) {
    (void)address;
    return remote ? remote : local;
}
#endif
void artemis_fast_udp_register(int fd, uint16_t port) {}
void artemis_fast_udp_unregister(int fd) {}
int artemis_fast_udp_recv(int fd, char *buf, int size, int timeout_ms) { return -2; }
int artemis_fast_udp_enet_send(int fd, uint16_t port, const void *buf, size_t size) { return -2; }
int artemis_fast_udp_enet_recv(int fd, char *buf, int size) { return -2; }
int artemis_fast_udp_enet_wait(int fd, uint32_t *condition, uint32_t timeout_ms) { return -2; }
