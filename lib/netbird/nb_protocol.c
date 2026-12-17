// NetBird shared/peerauth, shared/relay/messages and shared/signal/proto.
#include "nb_protocol.h"
#include "tweetnacl.h"
#include <string.h>

void nb_wipe(void *ptr, size_t len) {
    volatile uint8_t *p = ptr;
    while (len--) *p++ = 0;
}

void nb_auth_init(NbAuth *auth, const uint8_t wg_private[32]) {
    // Keep a stable, separate signing identity across logins using key.bin.
    static const char label[] = "artemis-netbird-ed25519-seed-v1";
    uint8_t input[sizeof(label) - 1 + 32];
    memcpy(input, label, sizeof(label) - 1);
    memcpy(input + sizeof(label) - 1, wg_private, 32);
    memset(auth, 0, sizeof(*auth));
    crypto_hash(auth->secret, input, sizeof(input));
    nb_ed25519_expand_seed(auth->secret);
    nb_wipe(input, sizeof(input));
}

static void put16(uint8_t *p, size_t n) {
    p[0] = (uint8_t)(n >> 8);
    p[1] = (uint8_t)n;
}

static void put64(uint8_t *p, uint64_t n) {
    for (int i = 7; i >= 0; --i, n >>= 8) p[i] = (uint8_t)n;
}

bool nb_proof(const NbAuth *auth, uint8_t service, const char *host, int64_t now, NbProof *proof) {
    static const char context[] = "netbird-peer-auth-proof-v1";
    if (!auth->len || auth->len > NB_TOKEN_MAX || now <= 0 ||
        (service != NB_RELAY && service != NB_SIGNAL)) return false;
    size_t n = strlen(host);
    if (n && host[n-1] == '.') --n;
    if (!n || n >= sizeof(proof->host)) return false;
    // The Switch resolver accepts IPv4 and ASCII DNS names (including A-labels).
    for (size_t i = 0; i < n; ++i) {
        char c = host[i];
        if (c >= 'A' && c <= 'Z') c += 'a' - 'A';
        if (!(c >= 'a' && c <= 'z') && !(c >= '0' && c <= '9') &&
            c != '-' && c != '.') return false;
        proof->host[i] = c;
    }
    proof->host[n] = 0;

    uint8_t msg[sizeof(context)-1 + 1 + 2 + NB_TOKEN_MAX + 8 + 1 + 255], *p = msg;
    memcpy(p, context, sizeof(context)-1); p += sizeof(context)-1;
    *p++ = service;
    put16(p, auth->len); p += 2;
    memcpy(p, auth->token, auth->len); p += auth->len;
    put64(p, now); p += 8;
    *p++ = (uint8_t)n;
    memcpy(p, proof->host, n); p += n;
    uint8_t signed_msg[64 + sizeof(msg)];
    unsigned long long written;
    if (crypto_sign(signed_msg, &written, msg, p-msg, auth->secret) != 0) return false;
    memcpy(proof->signature, signed_msg, 64);
    return true;
}

size_t nb_relay_auth(uint8_t *out, size_t cap, const uint8_t peer_id[36],
                     const NbAuth *auth, const char *host, int64_t now,
                     const uint8_t *legacy, size_t legacy_len) {
    if (cap < 42) return 0;
    const uint8_t header[] = {auth->len ? 2 : 1, 6, 0x21, 0x12, 0xa4, 0x42};
    memcpy(out, header, 6);
    memcpy(out+6, peer_id, 36);
    if (!auth->len) {
        if (legacy_len > cap-42) return 0;
        if (legacy_len) memcpy(out+42, legacy, legacy_len);
        return 42 + legacy_len;
    }
    NbProof proof;
    if (!nb_proof(auth, NB_RELAY, host, now, &proof)) return 0;
    size_t n = strlen(proof.host);
    if (44 + auth->len + 3 + 72 + n > cap) return 0;
    put16(out+42, auth->len);
    memcpy(out+44, auth->token, auth->len);
    uint8_t *ext = out + 44 + auth->len;
    ext[0] = 1; // proof TLV
    put16(ext+1, 72+n);
    put64(ext+3, now);
    memcpy(ext+11, proof.signature, 64);
    memcpy(ext+75, proof.host, n);
    return (size_t)(ext-out) + 75 + n;
}

bool nb_relay_response(const uint8_t *data, size_t len, uint8_t advertised,
                       char *address, size_t cap) {
    if (len < 3 || len > 8192 || !data[0] || data[0] > advertised || data[1] != 7)
        return false;
    size_t start = 2, n = len-2;
    if (data[0] == 2) {
        if (len < 4) return false;
        start = 4;
        n = ((size_t)data[2] << 8) | data[3];
        if (!n || n > len-start) return false;
    }
    if (n >= cap || memchr(data+start, 0, n)) return false;
    memcpy(address, data+start, n);
    address[n] = 0;
    return true;
}

// HPACK non-Huffman string with a 7-bit prefix (RFC 7541 section 5).
static bool literal(uint8_t *out, size_t cap, size_t *pos, const char *s) {
    size_t len = strlen(s), v = len;
    if (*pos >= cap) return false;
    if (v >= 127) {
        out[(*pos)++] = 127;
        v -= 127;
        while (v >= 128) {
            if (*pos >= cap) return false;
            out[(*pos)++] = (uint8_t)(128 | (v & 127));
            v >>= 7;
        }
    }
    if (*pos >= cap || len > cap-*pos-1) return false;
    out[(*pos)++] = (uint8_t)v;
    memcpy(out+*pos, s, len);
    *pos += len;
    return true;
}

bool nb_header(uint8_t *out, size_t cap, size_t *pos, const char *key, const char *value) {
    size_t i = *pos;
    if (i >= cap) return false;
    out[i++] = 0x10; // never index credentials
    if (!literal(out, cap, &i, key) || !literal(out, cap, &i, value)) return false;
    *pos = i;
    return true;
}

static bool varint(const uint8_t **p, const uint8_t *end, uint64_t *v) {
    *v = 0;
    for (unsigned shift = 0; shift < 64 && *p < end; shift += 7) {
        uint8_t b = *(*p)++;
        if (shift == 63 && b > 1) return false;
        *v |= (uint64_t)(b & 127) << shift;
        if (!(b & 128)) return true;
    }
    return false;
}

bool nb_signal_body(const uint8_t *body, size_t len, const uint8_t sender[32],
                    int *type, char *relay, size_t cap) {
    const uint8_t *p = body, *end = body + len;
    if (!cap) return false;
    *type = 0; // proto3 omits OFFER
    relay[0] = 0;
    while (p < end) {
        uint64_t tag, n;
        if (!varint(&p, end, &tag) || tag < 8) return false;
        uint64_t field = tag >> 3;
        unsigned wire = tag & 7;
        if ((field == 14 || field == 8) && wire != 2) return false;
        if (field == 1 && wire != 0) return false;
        if (wire == 0) {
            if (!varint(&p, end, &n)) return false;
            if (field == 1) {
                if (n > 2) return false; // OFFER, ANSWER or trickled ICE candidate
                *type = (int)n;
            }
            continue;
        }
        if (wire == 2) {
            if (!varint(&p, end, &n)) return false;
        } else if (wire == 1 || wire == 5) n = wire == 1 ? 8 : 4;
        else return false;
        if (n > (size_t)(end-p)) return false;
        if (field == 14 && (n != 32 || memcmp(sender, p, 32))) return false;
        if (field == 8) {
            if (n >= cap || memchr(p, 0, n)) return false;
            memcpy(relay, p, n);
            relay[n] = 0;
        }
        p += n;
    }
    return len != 0;
}
