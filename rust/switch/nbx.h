// The Rust connection owner scopes this flag to one Moonlight stream.
// Socket setup also runs on worker threads.
#include <stdatomic.h>
static atomic_bool adaptive_buffer;
void artemis_set_adaptive_buffer(bool enabled) {
    atomic_store_explicit(&adaptive_buffer, enabled, memory_order_relaxed);
}
bool artemis_adaptive_buffer(void) {
    return atomic_load_explicit(&adaptive_buffer, memory_order_relaxed);
}

typedef struct {
    u32 path, mtu, peak_bytes, drops;
} NbxStreamInfo;
_Static_assert(sizeof(NbxStreamInfo) == 16, "nbx:ctl command 7");

static bool probe_provider(const char* service, bool tailscale, u32 ip, bool playing, NbxStreamInfo* info) {
    SmServiceName name = smEncodeName(service);
    u8 present = 0;
    Service s = {0};
    Result rc = tipcDispatchInOut(smGetServiceSessionTipc(), 65100, name, present);
    if (R_FAILED(rc) || !(present & 1) || R_FAILED(smGetService(&s, service))) return false;
    u32 status[16] = {0};
    rc = serviceDispatchOut(&s, 0, status);
    bool ok = false;
    const bool routing = R_SUCCEEDED(rc) && status[1] == 3 && (status[5] & 9) == 1 &&
                         !status[8] && status[2] && status[2] != ip;
    if (!info) {
        // Menu availability checks only need command 0. Stream startup
        // separately verifies the destination before applying the policy.
        ok = routing && (tailscale ? status[0] == 3 : status[0] >= 6);
    } else if (routing && tailscale) {
        // tsnx:ctl v3 has no per-address lookup. Limit the fallback to
        // connected, routing, non-stalled Tailscale and CGNAT destinations.
        if (status[0] == 3 && (ip & 0xc0ffu) == 0x4064u) {
            *info = (NbxStreamInfo){.path = 4};
            ok = true;
        }
    } else if (routing && status[0] >= 6) {
        u64 request = ip | ((u64)playing << 32);
        ok = R_SUCCEEDED(serviceDispatchInOut(&s, 7, request, *info)) && info->path >= 1 && info->path <= 3;
    }
    serviceClose(&s);
    return ok;
}

bool artemis_nx_available(void) {
    if (R_FAILED(smInitialize())) return false;
    bool ready = probe_provider("nbx:ctl", false, 0, false, 0) ||
                 probe_provider("tsnx:ctl", true, 0, false, 0);
    smExit();
    return ready;
}

bool artemis_nbx_query(u32 ip, bool playing, NbxStreamInfo* info) {
    if (R_FAILED(smInitialize())) return false;
    bool ok = probe_provider("nbx:ctl", false, ip, playing, info);
    if (!ok && !playing) ok = probe_provider("tsnx:ctl", true, ip, false, info);
    smExit();
    return ok;
}
