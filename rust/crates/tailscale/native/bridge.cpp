#include "bridge.hpp"
#include "GameStreamPorts.hpp"
#if defined(__SWITCH__) && defined(ENABLE_TAILSCALE)
#include "providers/TailscaleProvider.hpp"
#endif

// Rust copies each view before the next refresh. No addresses into control
// worker storage or temporary strings cross this boundary.
struct TsPeer {
    const char *id, *name, *address, *os;
    const uint16_t* ports;
    size_t port_count, subnet_count;
    bool online;
};

extern "C" TsHandle* ar_ts_create() noexcept {
#if defined(__SWITCH__) && defined(ENABLE_TAILSCALE)
    try {
        auto provider = std::make_unique<TailscaleProvider>();
        if (provider->available())
            return new TsHandle{std::move(provider), {}, {}};
    } catch (...) {}
#endif
    return nullptr;
}

extern "C" void ar_ts_stop(TsHandle* h) noexcept {
    try { h->provider->stop(); } catch (...) {}
    h->active.reset();
    h->snapshot.clear();
}

extern "C" void ar_ts_destroy(TsHandle* h) noexcept {
    ar_ts_stop(h);
    delete h;
}

extern "C" bool ar_ts_start(TsHandle* h) noexcept {
    try {
        if (h->provider->available() && h->provider->start())
            return true;
    } catch (...) {}
    ar_ts_stop(h);
    return false;
}

extern "C" bool ar_ts_refresh(TsHandle* h, size_t* count) noexcept {
    try {
        h->provider->poll();
        h->snapshot = h->provider->peers();
        *count = h->snapshot.size();
        return *count <= 1024;
    } catch (...) { return false; }
}

extern "C" bool ar_ts_peer(const TsHandle* h, size_t i, TsPeer* out) noexcept {
    if (i >= h->snapshot.size()) return false;
    const auto& peer = h->snapshot[i];
    if (peer.peerId.empty() || peer.peerId.find('\0') != std::string::npos ||
        peer.address.find('\0') != std::string::npos ||
        peer.tcpPorts.size() > 256 || peer.subnets.size() > 64)
        return false;
    *out = {peer.peerId.c_str(), peer.name.c_str(), peer.address.c_str(),
            peer.os.c_str(), peer.tcpPorts.data(), peer.tcpPorts.size(),
            peer.subnets.size(), peer.online};
    return true;
}

extern "C" const char* ar_ts_subnet(const TsHandle* h, size_t i, size_t j) noexcept {
    if (i >= h->snapshot.size() || j >= h->snapshot[i].subnets.size()) return nullptr;
    const auto& subnet = h->snapshot[i].subnets[j];
    return subnet.find('\0') == std::string::npos ? subnet.c_str() : nullptr;
}

extern "C" void ar_ts_deactivate(TsHandle* h) noexcept {
    if (!h->active) return;
    try { h->provider->deactivateRoute(*h->active); } catch (...) { ar_ts_stop(h); }
    h->active.reset();
}

// Snapshot lookup in Rust is only a hint. Re-resolve with the authoritative
// directory just before each operation, preserving the custom port separately.
static bool matches(TsHandle* h, const RemoteRouteTarget& target) {
    std::string host;
    uint16_t port;
    artemis::remote::splitTargetHostPort(target.targetAddress, host, port);
    auto resolved = h->provider->resolveRoute(host);
    return resolved && resolved->mode == RemoteRouteMode::Proxy &&
           resolved->connectAddress == "127.0.0.1" && resolved->peerId == target.peerId &&
           resolved->peerAddress == target.peerAddress && resolved->targetAddress == host;
}

extern "C" bool ar_ts_activate(TsHandle* h, const char* id, const char* peer,
                               const char* address) noexcept {
    if (h->active) return false;
    try {
        RemoteRouteTarget target{id, peer, address, "127.0.0.1", RemoteRouteMode::Proxy};
        if (!matches(h, target)) return false;
        h->active = std::move(target);
        if (h->provider->activateRoute(*h->active) && matches(h, *h->active)) return true;
    } catch (...) {}
    ar_ts_deactivate(h);
    return false;
}

extern "C" bool ar_ts_prepare(TsHandle* h) noexcept {
    try {
        return h->active && matches(h, *h->active) &&
               h->provider->prepareRouteForStreaming(*h->active);
    } catch (...) { return false; }
}

extern "C" bool ar_ts_port(TsHandle* h, uint16_t port, bool udp) noexcept {
    try {
        return port && h->active && matches(h, *h->active) &&
               h->provider->ensureRoutePort(*h->active, port, port, udp);
    } catch (...) { return false; }
}
