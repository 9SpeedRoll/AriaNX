// Included in the staged netbird_core.c. One active peer, one IPv4 UDP
// component. Relay remains available during checks and after consent loss.
#include "nb_stun.h"
#include <errno.h>
#include <netdb.h>
#include <stdatomic.h>
#include <stdlib.h>
#include <strings.h>

#define NB_PAIRS 16
typedef struct {
    struct sockaddr_in dst;
    uint8_t tx[12], prev_tx[12];
    uint64_t sent;
    bool valid, nominated, pending, has_prev;
} NbPair;

typedef struct {
    int fd, count, selected;
    char peer[64], local[16], key[40], remote[128], password[256];
    uint8_t session[5], tie[8], hash[36];
    bool controller, announce;
    NbPair pairs[NB_PAIRS];
    uint64_t consent, nextCheck, nextOffer;
    struct sockaddr_in host, mapped;
} NbIce;

static NbIce ice = {.fd = -1, .selected = -1};
static Mutex ice_lock;
static Thread ice_thread;
static bool ice_started;
static atomic_bool ice_running, ice_restart;
static atomic_int ice_path, ice_rtt, ice_last_err;
static atomic_uint ice_drops, ice_sendq_drops, ice_udp_drops, ice_wg_rx, ice_wg_tx, ice_wg_tx_fail,
    ice_stun_rx, ice_stun_tx, ice_offers_sent;
static void hash_peer_id(const char *, uint8_t[36]);
extern bool signal_candidate(SignalClient *, const char *, const char *);
int netbird_direct_path(void) { return atomic_load(&ice_path); }
int netbird_direct_rtt(void) { return atomic_load(&ice_rtt); }
extern unsigned wg_ring_drops(void);
extern unsigned wg_ring_depth(void);
extern unsigned wg_prof_take_rx_pkts(void);
extern unsigned wg_prof_take_rx_kb(void);
extern unsigned wg_prof_take_decrypt_us(void);
extern void wg_prof_take_relay(unsigned *ws_us, unsigned *net_us, unsigned *gap_us,
                               unsigned *tx_pkt, unsigned *tx_us, unsigned *tx_max_us,
                               const char **cipher_out);
extern void artemis_fast_udp_stats(unsigned*, unsigned*, unsigned*, unsigned*);
static atomic_uint prof_lwip_us, prof_send_us, prof_udp_out, prof_udp_retries;
static atomic_bool ice_enabled = false;
static unsigned ice_tx_depth(void);
static void ice_start(void);
static void ice_stop(void);
void netbird_set_direct_udp(bool enabled) {
    bool prev = atomic_exchange(&ice_enabled, enabled);
    if (enabled == prev)
        return;
    if (g_ready) {
        if (enabled)
            ice_start();
        else
            ice_stop();
    }
}
static uint64_t ice_now(void) { return armGetSystemTick() / 19200; }
unsigned netbird_forward_drops(void) {
    return atomic_load(&ice_drops) + atomic_load(&ice_sendq_drops) + atomic_load(&ice_udp_drops) +
           wg_ring_drops();
}
void netbird_ice_diag(char *out, size_t cap) {
    if (!out || !cap)
        return;
    int fd, sel, cnt, rem;
    unsigned hport = 0;
    mutexLock(&ice_lock);
    fd = ice.fd;
    sel = ice.selected;
    cnt = ice.count;
    rem = ice.remote[0] ? 1 : 0;
    hport = ntohs(ice.host.sin_port);
    mutexUnlock(&ice_lock);
    unsigned lwip_ms = atomic_exchange_explicit(&prof_lwip_us, 0, memory_order_relaxed) / 1000u;
    unsigned send_ms = atomic_exchange_explicit(&prof_send_us, 0, memory_order_relaxed) / 1000u;
    unsigned udp_out = atomic_exchange_explicit(&prof_udp_out, 0, memory_order_relaxed);
    unsigned wg_ms = wg_prof_take_decrypt_us() / 1000u;
    unsigned ws_us = 0, net_us = 0, gap_us = 0, tx_pkt = 0, tx_us = 0, tx_max_us = 0;
    const char *cipher = "?";
    wg_prof_take_relay(&ws_us, &net_us, &gap_us, &tx_pkt, &tx_us, &tx_max_us, &cipher);
    unsigned tls_ms = (ws_us > net_us ? ws_us - net_us : 0u) / 1000u;
    unsigned net_ms = net_us / 1000u;
    unsigned gap_ms = gap_us / 1000u;
    unsigned tx_ms = tx_us / 1000u;
    unsigned tx_max_ms = tx_max_us / 1000u;
    unsigned rx_pkt = wg_prof_take_rx_pkts();
    unsigned rx_kb = wg_prof_take_rx_kb();
    unsigned fast_act = 0, fast_push = 0, fast_pop = 0, fast_drop = 0;
    artemis_fast_udp_stats(&fast_act, &fast_push, &fast_pop, &fast_drop);
    const char *short_cipher = cipher;
    if (short_cipher && !strncmp(short_cipher, "TLS-", 4))
        short_cipher += 4;
    snprintf(out, cap,
             "direct=%d ice=en%d(fd=%d,p=%u,c=%d,r=%d,s=%d,o=%u,stx=%u,srx=%u,itx=%u/%u) drops=%u(sq=%u,udp=%u,ring=%u) ring=%u fast=%u(%u/%u/d%u) | 1s: pkt=%u kb=%u out=%u tls=%ums net=%ums gap=%ums tx=%u/%ums(m%ums) wg=%ums lwip=%ums send=%ums [%s]",
             atomic_load(&ice_path), atomic_load(&ice_enabled) ? 1 : 0, fd, hport, cnt, rem, sel,
             atomic_load(&ice_offers_sent), atomic_load(&ice_stun_tx), atomic_load(&ice_stun_rx),
             ice_tx_depth(), atomic_load(&ice_wg_tx_fail),
             netbird_forward_drops(), atomic_load(&ice_sendq_drops),
             atomic_load(&ice_udp_drops), wg_ring_drops(), wg_ring_depth(),
             fast_act, fast_push, fast_pop, fast_drop,
             rx_pkt, rx_kb, udp_out, tls_ms, net_ms, gap_ms,
             tx_pkt, tx_ms, tx_max_ms, wg_ms, lwip_ms, send_ms,
             short_cipher ? short_cipher : "?");
}
static bool ice_equal(const struct sockaddr_in *a, const struct sockaddr_in *b) {
    return a->sin_addr.s_addr == b->sin_addr.s_addr && a->sin_port == b->sin_port;
}

static void ice_clear_path(void) {
    ice.selected = -1;
    ice.consent = 0;
    ice.nextCheck = 0;
    atomic_store(&ice_path, 0);
    atomic_store(&ice_rtt, -1);
}

static void ice_random_string(char *s, size_t n) {
    static const char alphabet[] =
        "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789+/";
    csrngGetRandomBytes(s, n);
    for (size_t i = 0; i < n; i++)
        s[i] = alphabet[(unsigned char)s[i] & 63];
    s[n] = 0;
}

static void ice_new_session(void) {
    ice_clear_path();
    ice.count = 0;
    ice.remote[0] = ice.password[0] = 0;
    ice_random_string(ice.local, 12);
    ice_random_string(ice.key, 32);
    csrngGetRandomBytes(ice.tie, sizeof ice.tie);
    csrngGetRandomBytes(ice.session, sizeof ice.session);
    ice.announce = true;
    ice.nextOffer = 0;
}

static void ice_select(int peer) {
    mutexLock(&ice_lock);
    const char *key = peer < 0 ? "" : g_login->peers[peer].public_key;
    if (strcmp(key, ice.peer)) {
        snprintf(ice.peer, sizeof ice.peer, "%s", key);
        ice.controller = strcmp(g_login->wg_pub_b64, key) > 0;
        if (*key)
            hash_peer_id(key, ice.hash);
        ice_new_session();
    }
    mutexUnlock(&ice_lock);
}

// The signal sender encrypts these fields for the selected WireGuard key.
// Inactive peers retain the existing relay-only offer.
uint16_t nb_ice_credentials(const char *peer, char out[64], uint8_t session[5]) {
    uint16_t port = 0;
    mutexLock(&ice_lock);
    if (ice.fd >= 0 && *ice.peer && !strcmp(peer, ice.peer)) {
        snprintf(out, 64, "%s:%s", ice.local, ice.key);
        memcpy(session, ice.session, 5);
        port = ntohs(ice.host.sin_port);
    }
    mutexUnlock(&ice_lock);
    return port;
}

static int ice_pair(struct sockaddr_in addr, bool authenticated) {
    for (int i = 0; i < ice.count; i++)
        if (ice_equal(&ice.pairs[i].dst, &addr))
            return i;
    const uint32_t ip = ntohl(addr.sin_addr.s_addr);
    if (!addr.sin_port || !(ip >> 24) || (ip >> 24) == 127 || (ip >> 28) >= 14 ||
        (ip & 0xffc00000u) == 0x64400000u || (ip & 0xffff0000u) == 0xa9fe0000u ||
        ice_equal(&addr, &ice.host) || ice.count >= NB_PAIRS - (authenticated ? 0 : 2))
        return -1;
    int idx = ice.count++;
    ice.pairs[idx] = (NbPair){.dst = addr};
    return idx;
}

void nb_ice_signal(const char *peer, int type, const uint8_t *value, size_t len) {
    if (!value || !len || len >= 512 || memchr(value, 0, len))
        return;
    char s[512];
    memcpy(s, value, len);
    s[len] = 0;
    mutexLock(&ice_lock);
    if (ice.fd < 0 || !*ice.peer || strcmp(peer, ice.peer))
        goto done;
    if (type == 2) {
        char ip[16], kind[12], transport[8];
        unsigned port;
        struct sockaddr_in addr = {.sin_family = AF_INET};
        if (sscanf(s, "%*s 1 %7s %*u %15s %5u typ %11s", transport, ip, &port, kind) == 4 &&
            !strcasecmp(transport, "udp") && port && port <= 65535 &&
            (!strcmp(kind, "host") || !strcmp(kind, "srflx") || !strcmp(kind, "prflx")) &&
            inet_pton(AF_INET, ip, &addr.sin_addr) == 1) {
            addr.sin_port = htons(port);
            ice_pair(addr, false);
        }
    } else {
        char *sep = strchr(s, ':');
        if (!sep || sep - s < 4 || sep - s >= sizeof ice.remote || strlen(sep + 1) < 22 ||
            strlen(sep + 1) >= sizeof ice.password)
            goto done;
        *sep++ = 0;
        if (strcmp(ice.remote, s) || strcmp(ice.password, sep)) {
            if (*ice.remote)
                ice.count = 0;
            ice_clear_path();
            strcpy(ice.remote, s);
            strcpy(ice.password, sep);
            ice.announce = true;
        } else if (!type)
            ice.announce = true;
    }
done:
    mutexUnlock(&ice_lock);
}

static bool ice_write(const void *data, size_t n, const struct sockaddr_in *dst) {
    if (!n)
        return false;
    ssize_t r = bsdSendTo(ice.fd, data, n, MSG_DONTWAIT, (const struct sockaddr *)dst, sizeof *dst);
    if (r == (ssize_t)n)
        return true;
#ifdef __SWITCH__
    atomic_store(&ice_last_err, g_bsdErrno);
#else
    atomic_store(&ice_last_err, errno);
#endif
    return false;
}

#define ICE_TX_SLOTS 128
typedef struct {
    struct sockaddr_in dst;
    uint16_t len;
    uint8_t data[1600];
} IceTxSlot;
static IceTxSlot ice_tx_ring[ICE_TX_SLOTS];
static Mutex ice_tx_mu;
static CondVar ice_tx_cv;
static bool ice_tx_sync_init;
static unsigned ice_tx_head, ice_tx_tail;
static Thread ice_tx_thread;
static bool ice_tx_started;

static unsigned ice_tx_depth(void) {
    if (!ice_tx_sync_init)
        return 0;
    mutexLock(&ice_tx_mu);
    unsigned d = ice_tx_head - ice_tx_tail;
    mutexUnlock(&ice_tx_mu);
    return d;
}

static void ice_tx_worker(void *arg) {
    (void)arg;
    while (atomic_load(&ice_running)) {
        mutexLock(&ice_tx_mu);
        while (ice_tx_head == ice_tx_tail && atomic_load(&ice_running))
            condvarWaitTimeout(&ice_tx_cv, &ice_tx_mu, 50000000ULL);
        if (!atomic_load(&ice_running)) {
            mutexUnlock(&ice_tx_mu);
            break;
        }
        IceTxSlot slot = ice_tx_ring[ice_tx_tail & (ICE_TX_SLOTS - 1)];
        ice_tx_tail++;
        mutexUnlock(&ice_tx_mu);
        int fd = ice.fd;
        if (fd >= 0) {
            ssize_t r = bsdSendTo(fd, slot.data, slot.len, MSG_DONTWAIT,
                                  (const struct sockaddr *)&slot.dst, sizeof slot.dst);
            if (r == (ssize_t)slot.len)
                atomic_fetch_add(&ice_wg_tx, 1);
            else {
#ifdef __SWITCH__
                atomic_store(&ice_last_err, g_bsdErrno);
#else
                atomic_store(&ice_last_err, errno);
#endif
                atomic_fetch_add(&ice_wg_tx_fail, 1);
            }
        }
    }
}

// Never put another peer's WireGuard packet on the nominated socket.
// Enqueues onto the async TX ring so callers (InputSend / lwIP) never block on
// Switch bsd:u bsdSendTo() while holding enetMutex + g_lwip_mutex + ice_lock.
static bool ice_send(const uint8_t *hash, const void *data, size_t n) {
    if (!hash || !data || n == 0 || n > 1600 || !atomic_load(&ice_path))
        return false;
    struct sockaddr_in dst;
    mutexLock(&ice_lock);
    bool match = ice.selected >= 0 && !memcmp(hash, ice.hash, 36);
    if (match)
        dst = ice.pairs[ice.selected].dst;
    mutexUnlock(&ice_lock);
    if (!match)
        return false;
    if (!ice_tx_started) {
        bool sent = ice_write(data, n, &dst);
        if (sent)
            atomic_fetch_add(&ice_wg_tx, 1);
        else
            atomic_fetch_add(&ice_wg_tx_fail, 1);
        return sent;
    }
    mutexLock(&ice_tx_mu);
    if (ice_tx_head - ice_tx_tail >= ICE_TX_SLOTS) {
        // Drop oldest queued packet to keep input latency bounded.
        ice_tx_tail++;
        atomic_fetch_add(&ice_wg_tx_fail, 1);
    }
    IceTxSlot *slot = &ice_tx_ring[ice_tx_head & (ICE_TX_SLOTS - 1)];
    slot->dst = dst;
    slot->len = (uint16_t)n;
    memcpy(slot->data, data, n);
    ice_tx_head++;
    condvarWakeOne(&ice_tx_cv);
    mutexUnlock(&ice_tx_mu);
    return true;
}

static void ice_check(NbPair *p, uint64_t now) {
    char username[160];
    snprintf(username, sizeof username, "%s:%s", ice.remote, ice.local);
    uint8_t msg[NB_STUN_MAX];
    if (p->pending) {
        memcpy(p->prev_tx, p->tx, 12);
        p->has_prev = true;
    }
    csrngGetRandomBytes(p->tx, 12);
    p->nominated = ice.controller && p->valid;
    size_t n =
        nb_binding(msg, p->tx, username, ice.password, ice.controller, p->nominated, ice.tie, NULL);
    p->sent = now;
    p->pending = ice_write(msg, n, &p->dst);
    if (p->pending)
        atomic_fetch_add(&ice_stun_tx, 1);
}

static void ice_nominate(int i, uint64_t now) {
    if (ice.selected != i) {
        ice.selected = i;
        ice.nextCheck = now;
        atomic_store(&ice_path, 1);
        NB_INFO("[ICE] nominated direct UDP path\n");
    }
    ice.consent = now;
}

static bool ice_input_locked(uint8_t *data, size_t n, struct sockaddr_in from, uint64_t now) {
    if (n < 4 || !*ice.remote)
        return false;
    if (data[0] >= 1 && data[0] <= 4 && !data[1] && !data[2] && !data[3]) {
        if (ice.selected >= 0 && ice_equal(&from, &ice.pairs[ice.selected].dst)) {
            ice.consent = now;
            atomic_fetch_add(&ice_wg_rx, 1);
            return true;
        }
        for (int i = 0; i < ice.count; i++) {
            if (ice.pairs[i].valid && ice_equal(&from, &ice.pairs[i].dst)) {
                atomic_fetch_add(&ice_wg_rx, 1);
                return true;
            }
        }
        return false;
    }
    if (n < 20 || nb_u32(data + 4) != NB_COOKIE)
        return false;
    atomic_fetch_add(&ice_stun_rx, 1);
    NbBinding binding;
    if (nb_u16(data) == 1) {
        char username[160];
        snprintf(username, sizeof username, "%s:%s", ice.local, ice.remote);
        if (!nb_parse_binding(data, n, username, ice.key, &binding))
            return false;
        if (binding.controlling == ice.controller)
            ice.controller = !binding.controlling;
        int i = ice_pair(from, true);
        if (i < 0)
            return false;
        uint8_t reply[NB_STUN_MAX];
        size_t size = nb_binding(reply, data + 8, NULL, ice.key, false, false, NULL, &from);
        if (!ice_write(reply, size, &from))
            return false;
        if (binding.use && !ice.controller)
            ice_nominate(i, now);
        if (!ice.pairs[i].pending && ice.selected < 0)
            ice_check(&ice.pairs[i], now);
    } else if (nb_u16(data) == 0x101) {
        for (int i = 0; i < ice.count; i++) {
            NbPair *p = &ice.pairs[i];
            bool match_cur = p->pending && !memcmp(p->tx, data + 8, 12);
            bool match_prev = p->has_prev && !memcmp(p->prev_tx, data + 8, 12);
            if ((!match_cur && !match_prev) || !ice_equal(&p->dst, &from))
                continue;
            if (!nb_parse_binding(data, n, NULL, ice.password, &binding))
                return false;
            if (match_cur)
                p->pending = false;
            p->has_prev = false;
            p->valid = true;
            if (ice.selected < 0 && p->nominated)
                ice_nominate(i, now);
            if (ice.selected == i) {
                ice.consent = now;
                if (match_cur)
                    atomic_store(&ice_rtt, (int)(now - p->sent));
            } else if (ice.selected < 0 && ice.controller)
                ice_check(p, now);
            return false;
        }
    }
    return false;
}

static void ice_input(uint8_t *data, size_t n, struct sockaddr_in from, uint64_t now) {
    if (ice_input_locked(data, n, from, now))
        wg_relay_input(data, n);
}

#ifdef __SWITCH__
static void ice_advertise(const char *peer, struct sockaddr_in host, struct sockaddr_in mapped) {
    char local[INET_ADDRSTRLEN], external[INET_ADDRSTRLEN], text[160];
    if (!inet_ntop(AF_INET, &host.sin_addr, local, sizeof local))
        return;
    snprintf(text, sizeof text, "1 1 udp 2130706431 %s %u typ host", local, ntohs(host.sin_port));
    signal_candidate(g_signal, peer, text);
    if (mapped.sin_port && !ice_equal(&mapped, &host) &&
        inet_ntop(AF_INET, &mapped.sin_addr, external, sizeof external)) {
        snprintf(text, sizeof text, "2 1 udp 1694498815 %s %u typ srflx raddr %s rport %u",
                 external, ntohs(mapped.sin_port), local, ntohs(host.sin_port));
        signal_candidate(g_signal, peer, text);
    }
}

static void ice_worker(void *unused) {
    (void)unused;
    struct sockaddr_in stun = {.sin_family = AF_INET};
    char server[288];
    snprintf(server, sizeof server, "%s", g_login->stun_uri);
    char *name = server;
    if (!strncmp(name, "stun:", 5))
        name += 5;
    if (!strncmp(name, "//", 2))
        name += 2;
    char *port = strchr(name, ':');
    if (port)
        *port++ = 0;
    unsigned number = port ? strtoul(port, NULL, 10) : 3478;
    if (*name && number && number <= 65535) {
        struct addrinfo hints = {.ai_family = AF_INET, .ai_socktype = SOCK_DGRAM}, *res = NULL;
        if (!getaddrinfo(name, NULL, &hints, &res)) {
            stun.sin_addr = ((struct sockaddr_in *)res->ai_addr)->sin_addr;
            stun.sin_port = htons(number);
            freeaddrinfo(res);
        }
    }
    uint64_t nextStun = 0;
    uint8_t stunID[12] = {0};
    bool outstanding = false;
    while (atomic_load(&ice_running)) {
        uint64_t now = ice_now();
        char peer[64] = {0};
        bool offer = false, advertise = false;
        struct sockaddr_in local, mapped;
        mutexLock(&ice_lock);
        if (atomic_exchange(&ice_restart, false)) {
            ice_new_session();
            nifmGetCurrentIpAddress(&ice.host.sin_addr.s_addr);
            ice.mapped.sin_port = 0;
            nextStun = 0;
            outstanding = false;
        }
        if (*ice.peer && ice.host.sin_addr.s_addr) {
            if (ice.selected >= 0 && now - ice.consent > 15000) {
                NB_INFO("[ICE] consent expired, reverting to relay\n");
                ice_clear_path();
            }
            if (stun.sin_port && now >= nextStun) {
                uint8_t msg[NB_STUN_MAX];
                csrngGetRandomBytes(stunID, sizeof stunID);
                size_t n = nb_binding(msg, stunID, NULL, NULL, false, false, NULL, NULL);
                outstanding = ice_write(msg, n, &stun);
                nextStun = now + (ice.mapped.sin_port ? 20000 : 3000);
            }
            strcpy(peer, ice.peer);
            local = ice.host;
            mapped = ice.mapped;
            // Send at most one offer per session; periodic re-offers with new
            // credentials tear down the remote peer's active stream.
            if (ice.selected < 0 && ice.nextOffer == 0) {
                offer = true;
                ice.nextOffer = 1;
            }
            // Signal RPCs can block. Never do them on an active UDP path.
            if (ice.selected < 0 && ice.announce && *ice.remote) {
                advertise = true;
                ice.announce = false;
            }
            if (*ice.remote && now >= ice.nextCheck) {
                if (ice.selected >= 0)
                    ice_check(&ice.pairs[ice.selected], now);
                else
                    for (int i = 0; i < ice.count; i++)
                        ice_check(&ice.pairs[i], now);
                ice.nextCheck = now + (ice.selected >= 0 ? 2000 : 450);
            }
        }
        mutexUnlock(&ice_lock);
        if (offer) {
            char relay[512], err[256];
            mutexLock(&g_relay_switch_mutex);
            memcpy(relay, g_selected_relay_url, sizeof relay);
            mutexUnlock(&g_relay_switch_mutex);
            signal_send_offer(g_signal, peer, relay, 0, err, sizeof err);
            atomic_fetch_add(&ice_offers_sent, 1);
        }
        if (advertise)
            ice_advertise(peer, local, mapped);
        struct pollfd pfd = {.fd = ice.fd, .events = POLLIN};
        int ready = bsdPoll(&pfd, 1, 20);
        if (ready < 0)
            svcSleepThread(20000000);
        if (ready <= 0)
            continue;
        for (int batch = 0; batch < 64; batch++) {
            uint8_t buf[2048];
            struct sockaddr_in from;
            socklen_t len = sizeof from;
            ssize_t n =
                bsdRecvFrom(ice.fd, buf, sizeof buf, MSG_DONTWAIT, (struct sockaddr *)&from, &len);
            if (n <= 0)
                break;
            bool deliver_wg = false;
            mutexLock(&ice_lock);
            if (outstanding && n >= 20 && ice_equal(&from, &stun) && !memcmp(buf + 8, stunID, 12)) {
                NbBinding result;
                if (nb_parse_binding(buf, n, NULL, NULL, &result)) {
                    outstanding = false;
                    if (!ice_equal(&result.mapped, &ice.mapped)) {
                        ice.mapped = result.mapped;
                        ice.announce = true;
                    }
                }
            } else
                deliver_wg = ice_input_locked(buf, n, from, ice_now());
            mutexUnlock(&ice_lock);
            if (deliver_wg)
                wg_relay_input(buf, n);
        }
    }
}

static void ice_start(void) {
    if (!atomic_load(&ice_enabled) || ice_started)
        return;
    int fd = bsdSocket(AF_INET, SOCK_DGRAM, IPPROTO_UDP);
    if (fd < 0)
        return;
    int size = 256 * 1024;
    bsdSetSockOpt(fd, SOL_SOCKET, SO_RCVBUF, &size, sizeof size);
    struct sockaddr_in addr = {.sin_family = AF_INET};
    socklen_t len = sizeof addr;
    // Switch bsd:u getsockname() can return sin_port == 0 after bind(port=0).
    // Bind an explicit random high UDP port first so ICE advertises a real port.
    bool bound = false;
    for (int attempt = 0; attempt < 8 && !bound; attempt++) {
        u16 rport = 0;
        csrngGetRandomBytes(&rport, sizeof rport);
        addr.sin_port = htons((uint16_t)(49152u + (rport % 16000u)));
        if (bsdBind(fd, (struct sockaddr *)&addr, len) == 0)
            bound = true;
    }
    if (!bound) {
        addr.sin_port = 0;
        if (bsdBind(fd, (struct sockaddr *)&addr, len) == 0 &&
            bsdGetSockName(fd, (struct sockaddr *)&addr, &len) == 0)
            bound = true;
    }
    if (!bound || R_FAILED(nifmGetCurrentIpAddress(&addr.sin_addr.s_addr))) {
        bsdClose(fd);
        return;
    }
    if (!ice_tx_sync_init) {
        mutexInit(&ice_tx_mu);
        condvarInit(&ice_tx_cv);
        ice_tx_sync_init = true;
    }
    mutexLock(&ice_tx_mu);
    ice_tx_head = ice_tx_tail = 0;
    mutexUnlock(&ice_tx_mu);
    mutexLock(&ice_lock);
    ice.host = addr;
    ice.fd = fd;
    atomic_store(&ice_running, true);
    atomic_store(&ice_drops, 0);
    ice_started = R_SUCCEEDED(threadCreate(&ice_thread, ice_worker, NULL, NULL, 0x10000, 0x2c, 1));
    if (ice_started && R_FAILED(threadStart(&ice_thread))) {
        threadClose(&ice_thread);
        ice_started = false;
    }
    if (ice_started) {
        ice_tx_started =
            R_SUCCEEDED(threadCreate(&ice_tx_thread, ice_tx_worker, NULL, NULL, 0x8000, 0x28, 1));
        if (ice_tx_started && R_FAILED(threadStart(&ice_tx_thread))) {
            threadClose(&ice_tx_thread);
            ice_tx_started = false;
        }
    }
    if (!ice_started) {
        bsdClose(fd);
        ice.fd = -1;
        atomic_store(&ice_running, false);
    }
    mutexUnlock(&ice_lock);
}

static void ice_stop(void) {
    atomic_store(&ice_running, false);
    if (ice_tx_sync_init) {
        mutexLock(&ice_tx_mu);
        condvarWakeAll(&ice_tx_cv);
        mutexUnlock(&ice_tx_mu);
    }
    if (ice_tx_started) {
        threadWaitForExit(&ice_tx_thread);
        threadClose(&ice_tx_thread);
        ice_tx_started = false;
    }
    if (ice_started) {
        threadWaitForExit(&ice_thread);
        threadClose(&ice_thread);
        ice_started = false;
    }
    mutexLock(&ice_lock);
    ice_clear_path();
    if (ice.fd >= 0)
        bsdClose(ice.fd);
    memset(&ice, 0, sizeof ice);
    ice.fd = ice.selected = -1;
    mutexUnlock(&ice_lock);
}
#endif
