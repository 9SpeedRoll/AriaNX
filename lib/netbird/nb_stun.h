#pragma once
// IPv4 Binding messages for a single ICE component (RFC 8445 / RFC 8489).
#include <stdint.h>
#include <stdbool.h>
#include <string.h>
#include <arpa/inet.h>

#ifdef __SWITCH__
#include <mbedtls/md.h>
static bool nb_mac(const char *key, const uint8_t *p, size_t n, uint8_t out[20]) {
    const mbedtls_md_info_t *md = mbedtls_md_info_from_type(MBEDTLS_MD_SHA1);
    return md && !mbedtls_md_hmac(md, (const uint8_t *)key, strlen(key), p, n, out);
}
#else
#include <openssl/hmac.h>
static bool nb_mac(const char *key, const uint8_t *p, size_t n, uint8_t out[20]) {
    return HMAC(EVP_sha1(), key, (int)strlen(key), p, n, out, NULL) != NULL;
}
#endif

#define NB_COOKIE 0x2112a442u
#define NB_STUN_MAX 512
static uint16_t nb_u16(const uint8_t *p) { return (uint16_t)(p[0] << 8 | p[1]); }
static uint32_t nb_u32(const uint8_t *p) { return (uint32_t)nb_u16(p) << 16 | nb_u16(p + 2); }
static void nb_put16(uint8_t *p, uint16_t v) {
    p[0] = v >> 8;
    p[1] = v;
}
static void nb_put32(uint8_t *p, uint32_t v) {
    nb_put16(p, v >> 16);
    nb_put16(p + 2, v);
}

static uint32_t nb_fingerprint(const uint8_t *buf, size_t n) {
    uint32_t crc = 0xffffffffu;
    while (n--) {
        crc ^= *buf++;
        for (unsigned i = 0; i < 8; ++i)
            crc = (crc >> 1) ^ ((crc & 1) ? 0xedb88320u : 0);
    }
    return ~crc ^ 0x5354554eu;
}

static size_t nb_attr(uint8_t *p, unsigned type, const void *v, size_t len) {
    size_t padded = (len + 3) & ~(size_t)3;
    nb_put16(p, type);
    nb_put16(p + 2, len);
    if (len)
        memcpy(p + 4, v, len);
    memset(p + 4 + len, 0, padded - len);
    return 4 + padded;
}

static size_t nb_binding(uint8_t out[NB_STUN_MAX], const uint8_t id[12], const char *user,
                         const char *password, bool controlling, bool nominate,
                         const uint8_t tie[8], const struct sockaddr_in *reply) {
    nb_put16(out, reply ? 0x101 : 1);
    nb_put16(out + 2, 0);
    nb_put32(out + 4, NB_COOKIE);
    memcpy(out + 8, id, 12);
    size_t n = 20;
    if (reply) {
        uint8_t addr[8] = {0, 1};
        nb_put16(addr + 2, ntohs(reply->sin_port) ^ (NB_COOKIE >> 16));
        nb_put32(addr + 4, ntohl(reply->sin_addr.s_addr) ^ NB_COOKIE);
        n += nb_attr(out + n, 0x20, addr, 8);
    } else if (user) {
        if (strlen(user) > 320 || !password || !tie)
            return 0;
        n += nb_attr(out + n, 6, user, strlen(user));
        const uint32_t priority = htonl(0x6effffff);
        n += nb_attr(out + n, 0x24, &priority, 4);
        n += nb_attr(out + n, controlling ? 0x802a : 0x8029, tie, 8);
        if (controlling && nominate)
            n += nb_attr(out + n, 0x25, NULL, 0);
    }
    if (password) {
        uint8_t digest[20];
        nb_put16(out + 2, n + 24 - 20);
        if (!nb_mac(password, out, n, digest))
            return 0;
        n += nb_attr(out + n, 8, digest, 20);
    }
    nb_put16(out + 2, n + 8 - 20);
    nb_put16(out + n, 0x8028);
    nb_put16(out + n + 2, 4);
    nb_put32(out + n + 4, nb_fingerprint(out, n));
    return n + 8;
}

typedef struct {
    bool use, controlling, controlled, priority;
    struct sockaddr_in mapped;
} NbBinding;

static bool nb_parse_binding(uint8_t *p, size_t n, const char *user, const char *password,
                             NbBinding *b) {
    if (n < 20 || n > 2048 || nb_u16(p + 2) != n - 20 || nb_u32(p + 4) != NB_COOKIE ||
        nb_u16(p) != (user ? 1 : 0x101))
        return false;
    memset(b, 0, sizeof(*b));
    bool integrity = false, named = false;
    for (size_t i = 20; i < n;) {
        if (n - i < 4)
            return false;
        unsigned type = nb_u16(p + i), len = nb_u16(p + i + 2);
        const uint8_t *v = p + i + 4;
        size_t next = i + 4 + ((len + 3u) & ~3u);
        if (next > n)
            return false;
        if (type == 0x8028) {
            // netbirdio/ice appends AttrCandidatePairID after calculating
            // FINGERPRINT. Ignore only that bounded, unauthenticated trailer.
            if (len != 4)
                return false;
            if (next != n) {
                if (!integrity || n - next < 4 || nb_u16(p + next) != 0x8100)
                    return false;
                unsigned pair_len = nb_u16(p + next + 2);
                if (!pair_len || pair_len > 256 || n - next != 4 + ((pair_len + 3u) & ~3u))
                    return false;
            }
            nb_put16(p + 2, next - 20);
            uint32_t crc = nb_fingerprint(p, i);
            nb_put16(p + 2, n - 20);
            if (nb_u32(v) != crc)
                return false;
            break;
        } else if (integrity) {
            // Never act on unauthenticated attributes after MESSAGE-INTEGRITY.
            return false;
        } else if (type == 8) {
            uint8_t mac[20];
            if (!password || len != 20)
                return false;
            nb_put16(p + 2, next - 20);
            bool ok = nb_mac(password, p, i, mac);
            nb_put16(p + 2, n - 20);
            if (!ok)
                return false;
            unsigned diff = 0;
            for (unsigned j = 0; j < 20; j++)
                diff |= mac[j] ^ v[j];
            if (diff)
                return false;
            integrity = true;
        } else if (type == 6) {
            if (!user || named || len != strlen(user) || memcmp(v, user, len))
                return false;
            named = true;
        } else if (type == 0x20 && len == 8 && v[1] == 1) {
            b->mapped.sin_family = AF_INET;
            b->mapped.sin_port = htons(nb_u16(v + 2) ^ (NB_COOKIE >> 16));
            b->mapped.sin_addr.s_addr = htonl(nb_u32(v + 4) ^ NB_COOKIE);
        } else if (type == 0x25 && !len)
            b->use = true;
        else if (type == 0x802a && len == 8)
            b->controlling = true;
        else if (type == 0x8029 && len == 8)
            b->controlled = true;
        else if (type == 0x24 && len == 4)
            b->priority = true;
        i = next;
    }
    if (password && !integrity)
        return false;
    return user ? named && b->priority && b->controlled != b->controlling : b->mapped.sin_port != 0;
}
