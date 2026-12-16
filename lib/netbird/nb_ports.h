#pragma once
#include <stdint.h>

// Local sockets stay fixed. Readers on the accept and UDP threads see the
// latest serverinfo, launch and RTSP SETUP replies for the active route.
enum { NB_HTTP = 47989, NB_HTTPS = 47984, NB_RTSP = 48010, NB_MIC = 48001 };

typedef struct {
    uint16_t http;
    uint16_t https, rtsp, audio, video, control, mic;
} NbPorts;

static inline uint16_t nb_offset_port(uint16_t http, uint16_t local) {
    int port = (int)http + local - NB_HTTP;
    return port > 0 && port <= 65535 ? (uint16_t)port : local;
}

static inline uint16_t *nb_port_slot(NbPorts *ports, uint16_t local) {
    switch (local) {
        case NB_HTTPS: return &ports->https;
        case NB_RTSP: return &ports->rtsp;
        case 48000: return &ports->audio;
        case 47998: return &ports->video;
        case 47999: return &ports->control;
        case NB_MIC: return &ports->mic;
        default: return 0;
    }
}

static inline uint16_t nb_destination(NbPorts *ports, uint16_t local) {
    uint16_t *slot = nb_port_slot(ports, local);
    uint16_t port = slot ? __atomic_load_n(slot, __ATOMIC_ACQUIRE) : 0;
    return port ? port : nb_offset_port(ports->http, local);
}

static inline void nb_advertised_port(NbPorts *ports, uint16_t local, uint16_t remote) {
    uint16_t *slot = nb_port_slot(ports, local);
    if (slot) __atomic_store_n(slot, remote, __ATOMIC_RELEASE);
}
