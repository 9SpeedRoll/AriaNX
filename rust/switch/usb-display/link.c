#include "link.h"
#include <string.h>

typedef uint8_t Byte;
static const Byte local_mac[] = {2, 0, 0, 0, 0, 1};
static const Byte local[] = {192, 168, 247, 1}, pc[] = {192, 168, 247, 2};
static const Byte ones[6] = {255, 255, 255, 255, 255, 255};
static const Byte zero[6] = {0};
enum { LEASE = 3600 };

static unsigned be(const Byte *p) { return p[0] * 256u + p[1]; }
static void put(Byte *p, unsigned n) {
    p[0] = (Byte)(n >> 8);
    p[1] = (Byte)n;
}

static unsigned sum(const Byte *p, size_t n, unsigned s) {
    for (; n >= 2; n -= 2, p += 2)
        s += be(p);
    if (n)
        s += p[0] * 256u;
    while (s >> 16)
        s = (s & 65535) + (s >> 16);
    return s;
}

void expire_link(Link *l, uint64_t now) {
    if (l->lease_until && now >= l->lease_until)
        *l = (Link){0};
}

// BOOTP reply with only mask, lease and server ID. One peer on a private wire.
static size_t dhcp(Link *l, uint64_t now, const Byte *mac, const Byte *p, size_t n, Byte *r) {
    if (n < 241 || memcmp(p, "\1\1\6\0", 4) || memcmp(mac, p + 28, 6) || memcmp(p + 24, zero, 4) ||
        memcmp(p + 236, "\x63\x82\x53\x63", 4))
        return 0;
    const Byte *requested = NULL, *server = NULL;
    unsigned type = 0;
    bool end = false;
    for (size_t i = 240; i < n;) {
        unsigned option = p[i++];
        if (!option)
            continue;
        if (option == 255) {
            end = true;
            break;
        }
        if (i == n)
            return 0;
        unsigned len = p[i++];
        if (len > n - i)
            return 0;
        if (option == 53) {
            if (type || len != 1 || !p[i])
                return 0;
            type = p[i];
        } else if (option == 50 || option == 54) {
            const Byte **field = option == 50 ? &requested : &server;
            if (*field || len != 4)
                return 0;
            *field = p + i;
        }
        i += len;
    }
    if (!end || (server && memcmp(server, local, 4)) || (l->lease_until && memcmp(l->peer, mac, 6)))
        return 0;
    if (type == 7 && !memcmp(p + 12, pc, 4)) {
        *l = (Link){0};
        return 0;
    }
    unsigned answer;
    if (type == 1)
        answer = 2;
    else if (type == 3) {
        if (!requested && !memcmp(p + 12, zero, 4))
            return 0;
        answer = memcmp(requested ? requested : p + 12, pc, 4) ? 6 : 5;
        if (answer == 5) {
            memcpy(l->peer, mac, 6);
            l->lease_until = now + LEASE;
        }
    } else
        return 0;
    memset(r, 0, 300);
    memcpy(r, p, 12);
    r[0] = 2;
    memcpy(r + 28, mac, 6);
    memcpy(r + 236, p + 236, 4);
    Byte options[] = {53, 1, (Byte)answer, 54, 4, 192, 168, 247, 1, 255};
    memcpy(r + 240, options, sizeof options);
    if (answer != 6) {
        memcpy(r + 16, pc, 4);
        const Byte lease[] = {51, 4, 0, 0, LEASE >> 8, LEASE & 255, 1, 4, 255, 255, 255, 252, 255};
        memcpy(r + 249, lease, sizeof lease);
    }
    return 300;
}

static size_t discovery(Link *l, const Byte *p, size_t n, Byte *r) {
    static const char offer[] = "ARIANX/1 OFFER ", ack[] = "ARIANX/1 ACK ";
    const size_t nonce = sizeof offer - 1, space = nonce + 16;
    if (n < space + 2 || n > space + 6 || memcmp(p, offer, nonce) || p[space] != ' ')
        return 0;
    for (size_t i = nonce; i < space; i++)
        if (!((p[i] >= '0' && p[i] <= '9') || (p[i] >= 'a' && p[i] <= 'f')))
            return 0;
    unsigned port = 0;
    for (size_t i = space + 1; i < n; i++) {
        if (p[i] < '0' || p[i] > '9')
            return 0;
        port = port * 10 + p[i] - '0';
    }
    if (!port || port > 65535)
        return 0;
    l->candidate_port = (uint16_t)port;
    memcpy(r, ack, sizeof ack - 1);
    memcpy(r + sizeof ack - 1, p + nonce, 16);
    return sizeof ack - 1 + 16;
}

size_t reply_frame(Link *l, uint64_t now, const Byte *f, size_t n, Byte *r) {
    expire_link(l, now);
    if (n < 42 || n > FRAME_SIZE || (f[6] & 1) || !memcmp(f + 6, zero, 6) ||
        (memcmp(f, local_mac, 6) && memcmp(f, ones, 6)))
        return 0;
    memcpy(r, f + 6, 6);
    memcpy(r + 6, local_mac, 6);
    memcpy(r + 12, f + 12, 2);
    if (be(f + 12) == 0x806) {
        if (memcmp(f + 14, "\0\1\10\0\6\4\0\1", 8) || memcmp(f + 22, f + 6, 6) ||
            memcmp(f + 38, local, 4))
            return 0;
        memcpy(r + 14, f + 14, 8);
        r[21] = 2;
        memcpy(r + 22, local_mac, 6);
        memcpy(r + 28, local, 4);
        memcpy(r + 32, f + 22, 10);
        memset(r + 42, 0, 18);
        return 60;
    }
    const Byte *ip = f + 14, *udp = ip + 20;
    unsigned len = be(ip + 2);
    if (be(f + 12) != 0x800 || ip[0] != 0x45 || len < 28 || len > n - 14 || (be(ip + 6) & 0xbfff) ||
        sum(ip, 20, 0) != 65535)
        return 0;
    bool peer = l->lease_until && !memcmp(f + 6, l->peer, 6) && !memcmp(ip + 12, pc, 4) &&
                !memcmp(ip + 16, local, 4);
    Byte *out = r + 14, *u = out + 20;
    memset(out, 0, 20);
    out[0] = 0x45;
    out[8] = 64;
    out[9] = ip[9];
    memcpy(out + 12, local, 4);
    memcpy(out + 16, pc, 4);
    if (ip[9] == 1 && peer && be(udp) == 0x800 && sum(udp, len - 20, 0) == 65535) {
        memcpy(u, udp, len - 20);
        u[0] = u[2] = u[3] = 0;
        put(u + 2, 65535 - sum(u, len - 20, 0));
    } else {
        if (ip[9] != 17 || be(udp + 4) != len - 20 || !be(udp) ||
            (be(udp + 6) && sum(udp, len - 20, sum(ip + 12, 8, 17 + len - 20)) != 65535))
            return 0;
        size_t payload;
        if (be(udp) == 68 && be(udp + 2) == 67 &&
            (!memcmp(ip + 12, zero, 4) || !memcmp(ip + 12, pc, 4)) &&
            (!memcmp(ip + 16, ones, 4) || !memcmp(ip + 16, local, 4))) {
            payload = dhcp(l, now, f + 6, udp + 8, len - 28, u + 8);
            if (!payload)
                return 0;
            if (u[8 + 242] == 6 || memcmp(ip + 12, pc, 4)) {
                memcpy(r, ones, 6);
                memcpy(out + 16, ones, 4);
            }
        } else if (peer && be(udp + 2) == 49371) {
            payload = discovery(l, udp + 8, len - 28, u + 8);
            if (!payload)
                return 0;
        } else
            return 0;
        len = 28 + (unsigned)payload;
        memcpy(u, udp + 2, 2);
        memcpy(u + 2, udp, 2);
        put(u + 4, len - 20);
        put(u + 6, 0);
        unsigned checksum = 65535 - sum(u, len - 20, sum(out + 12, 8, 17 + len - 20));
        put(u + 6, checksum ? checksum : 65535);
    }
    put(out + 2, len);
    put(out + 10, 65535 - sum(out, 20, 0));
    if (len < 46)
        memset(out + len, 0, 46 - len);
    return len < 46 ? 60 : 14 + len;
}

static unsigned le(const Byte *p) { return p[0] + 256u * p[1]; }
static void word(Byte *p, unsigned n) {
    p[0] = (Byte)n;
    p[1] = (Byte)(n >> 8);
}

// NTH16 and one NDP16 without CRC. Validate the entire table before dispatch.
bool read_ntb(const Byte *b, size_t n, FrameHandler handle) {
    if (n < 28 || n > NTB_SIZE || memcmp(b, "NCMH\14\0", 6) || (le(b + 8) != n && le(b + 8) != 0))
        return false;
    unsigned d = le(b + 10);
    if (d < 12 || (d & 3) || d + 16 > n || memcmp(b + d, "NCM0", 4) || le(b + d + 6))
        return false;
    unsigned size = le(b + d + 4);
    if (size < 16 || size > 8 + 4 * 17 || (size & 3) || d + size > n)
        return false;
    unsigned i = d + 8;
    for (; i < d + size; i += 4) {
        unsigned a = le(b + i), len = le(b + i + 2);
        if (!a && !len)
            break;
        if (a < 12 || len < 14 || len > FRAME_SIZE || a + len > n || (a < d + size && a + len > d))
            return false;
        for (unsigned j = d + 8; j < i; j += 4)
            if (a < le(b + j) + le(b + j + 2) && a + len > le(b + j))
                return false;
    }
    if (i == d + size || i == d + 8)
        return false;
    for (unsigned j = d + 8; j < i; j += 4)
        if (!handle(b + le(b + j), le(b + j + 2)))
            return false;
    return true;
}

// Caller places Ethernet at offset 30 so the IP payload is 4-byte aligned.
size_t write_ntb(Byte *b, size_t n, uint16_t seq) {
    if (n < 14 || n > FRAME_SIZE)
        return 0;
    memset(b, 0, 30);
    memcpy(b, "NCMH", 4);
    word(b + 4, 12);
    word(b + 6, seq);
    word(b + 8, 30 + (unsigned)n);
    word(b + 10, 12);
    memcpy(b + 12, "NCM0", 4);
    word(b + 16, 16);
    word(b + 20, 30);
    word(b + 22, (unsigned)n);
    return n + 30;
}
