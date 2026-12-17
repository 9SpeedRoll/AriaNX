// Compile with the packet-processing portion of nb_ice.inc on Linux.
// The optional Go peer driver exchanges real UDP packets with netbirdio/ice.
#include <assert.h>
#include <stdint.h>
#include <stdlib.h>
#include <stdio.h>
#include <poll.h>
#include <sys/random.h>
#include <time.h>
#include <unistd.h>
#include "nb_stun.h"

typedef int Mutex, Thread, SignalClient;
#define mutexLock(m) ((void)(m))
#define mutexUnlock(m) ((void)(m))
#define bsdSendTo sendto
#define NB_INFO(...) fprintf(stderr, __VA_ARGS__)
#define csrngGetRandomBytes(s, n) assert(getrandom(s, n, 0) == (ssize_t)(n))
static struct {
    char *wg_pub_b64;
    struct {
        char *public_key;
    } peers[1];
} login_data, *g_login = &login_data;
static uint64_t armGetSystemTick(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return ((uint64_t)t.tv_sec * 1000 + t.tv_nsec / 1000000) * 19200;
}
static int received;
static void wg_relay_input(const uint8_t *data, size_t n) {
    assert(n == 5 && data[4] == 99);
    received++;
}
static unsigned wg_ring_drops(void) { return 0; }
static void hash_peer_id(const char *key, uint8_t out[36]) { memset(out, *key, 36); }
#include "nb_ice.inc"

int main(int argc, char **argv) {
    uint8_t msg[2048], id[12] = {1}, tie[8] = {4};
    NbBinding b;
    const char *key = "123456789012345678901234";
    size_t n = nb_binding(msg, id, "local:peer", key, true, true, tie, NULL);
    assert(nb_parse_binding(msg, n, "local:peer", key, &b) && b.use && b.controlling);
    for (size_t i = 0; i < n; i++)
        assert(!nb_parse_binding(msg, i, "local:peer", key, &b));
    assert(!nb_parse_binding(msg, n, "peer:local", key, &b));
    assert(!nb_parse_binding(msg, n, "local:peer", "wrong", &b));
    msg[n - 1] ^= 1;
    assert(!nb_parse_binding(msg, n, "local:peer", key, &b));
    msg[n - 1] ^= 1;
    size_t extended = n + nb_attr(msg + n, 0x8100, "abc:def", 7);
    nb_put16(msg + 2, extended - 20);
    assert(nb_parse_binding(msg, extended, "local:peer", key, &b));
    nb_put16(msg + n, 0x25);
    assert(!nb_parse_binding(msg, extended, "local:peer", key, &b));
    struct sockaddr_in addr = {.sin_family = AF_INET, .sin_port = htons(35123)};
    inet_pton(AF_INET, "192.0.2.25", &addr.sin_addr);
    n = nb_binding(msg, id, NULL, NULL, false, false, NULL, &addr);
    assert(nb_parse_binding(msg, n, NULL, NULL, &b) && ice_equal(&b.mapped, &addr));
    ice.fd = socket(AF_INET, SOCK_DGRAM, 0);
    assert(ice.fd >= 0);
    g_login->wg_pub_b64 = argc > 1 && !strcmp(argv[1], "controlled") ? "a" : "z";
    g_login->peers[0].public_key = "peer";
    ice_select(0);
    const char *candidate = "1 1 udp 123 192.0.2.25 35123 typ host";
    nb_ice_signal("other", 2, (const uint8_t *)candidate, strlen(candidate));
    assert(!ice.count);
    uint8_t other[36] = {0};
    ice_pair(addr, true);
    ice_nominate(0, 1);
    assert(!ice_send(other, msg, n));
    strcpy(ice.remote, "peer");
    uint8_t packet[] = {4, 0, 0, 0, 99};
    addr.sin_port++;
    ice_input(packet, sizeof packet, addr, 2);
    assert(!received);
    ice_new_session();
    assert(!netbird_direct_path() && !ice.count && !ice_send(ice.hash, msg, n));
    if (argc == 1) {
        puts("ICE packet tests passed");
        return 0;
    }
    assert(argc == 4);
    nb_ice_signal("peer", 1, (uint8_t *)argv[2], strlen(argv[2]));
    nb_ice_signal("peer", 2, (uint8_t *)argv[3], strlen(argv[3]));
    assert(ice.count && *ice.remote);
    assert(!connect(ice.fd, (struct sockaddr *)&ice.pairs[0].dst, sizeof addr));
    socklen_t len = sizeof addr;
    assert(!getsockname(ice.fd, (struct sockaddr *)&addr, &len));
    printf("%s:%s\n1 1 udp 2130706431 %s %d typ host\n", ice.local, ice.key,
           inet_ntoa(addr.sin_addr), ntohs(addr.sin_port));
    fflush(stdout);
    uint64_t end = ice_now() + 8000;
    while (ice_now() < end && (!received || netbird_direct_rtt() < 0)) {
        uint64_t now = ice_now();
        if (now >= ice.nextCheck) {
            ice_check(&ice.pairs[0], now);
            ice.nextCheck = now + 450;
        }
        struct pollfd f = {.fd = ice.fd, .events = POLLIN};
        if (poll(&f, 1, 20) > 0) {
            ssize_t got = recv(ice.fd, msg, sizeof msg, 0);
            if (got > 0)
                ice_input(msg, got, ice.pairs[0].dst, ice_now());
        }
    }
    assert(received && netbird_direct_path() && netbird_direct_rtt() >= 0);
}
