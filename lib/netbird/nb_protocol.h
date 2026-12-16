#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

enum { NB_RELAY = 1, NB_SIGNAL = 2, NB_TOKEN_MAX = 512 };

typedef struct {
    uint8_t secret[64]; // Ed25519 seed || public key
    uint8_t token[NB_TOKEN_MAX];
    size_t len;
} NbAuth;

typedef struct {
    char host[256];
    uint8_t signature[64];
} NbProof;

void nb_auth_init(NbAuth *auth, const uint8_t wg_private[32]);
void nb_wipe(void *ptr, size_t len);
bool nb_proof(const NbAuth *auth, uint8_t service, const char *host, int64_t now, NbProof *proof);
size_t nb_relay_auth(uint8_t *out, size_t cap, const uint8_t peer_id[36],
                     const NbAuth *auth, const char *host, int64_t now,
                     const uint8_t *legacy, size_t legacy_len);
bool nb_relay_response(const uint8_t *data, size_t len, uint8_t advertised,
                       char *address, size_t cap);
bool nb_header(uint8_t *out, size_t cap, size_t *pos, const char *key, const char *value);
bool nb_signal_body(const uint8_t *body, size_t len, const uint8_t sender[32],
                    int *type, char *relay, size_t cap);
