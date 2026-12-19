// C++ exceptions must never unwind through Rust's extern "C" frames.
// build.sh renames the implementation symbols, keeping this public ABI
// checked against the same header as the implementation.
#include "wg_nx.h"
#include <exception>

#define IMPL(name) extern "C" decltype(name) impl_##name
IMPL(wg_nx_is_real_backend);
IMPL(wg_nx_tunnel_create);
IMPL(wg_nx_tunnel_start);
IMPL(wg_nx_tunnel_address);
IMPL(wg_nx_tunnel_can_route);
IMPL(wg_nx_tunnel_activate_route);
IMPL(wg_nx_tunnel_prepare_stream);
IMPL(wg_nx_tunnel_add_port);
IMPL(wg_nx_tunnel_deactivate_route);
IMPL(wg_nx_tunnel_destroy);
#undef IMPL

extern "C" int wg_nx_is_real_backend() try {
    return impl_wg_nx_is_real_backend();
} catch (...) { return 0; }

extern "C" WgNxTunnel *wg_nx_tunnel_create(const char *config) try {
    return impl_wg_nx_tunnel_create(config);
} catch (...) { return nullptr; }

extern "C" int wg_nx_tunnel_start(WgNxTunnel *t) try {
    return impl_wg_nx_tunnel_start(t);
} catch (...) { return -1; }

extern "C" const char *wg_nx_tunnel_address(WgNxTunnel *t) try {
    return impl_wg_nx_tunnel_address(t);
} catch (...) { return nullptr; }

extern "C" int wg_nx_tunnel_can_route(WgNxTunnel *t, const char *ip) try {
    return impl_wg_nx_tunnel_can_route(t, ip);
} catch (...) { return 0; }

extern "C" int wg_nx_tunnel_activate_route(WgNxTunnel *t, const char *key) try {
    return impl_wg_nx_tunnel_activate_route(t, key);
} catch (...) { return -1; }

extern "C" int wg_nx_tunnel_prepare_stream(WgNxTunnel *t, const char *key) try {
    return impl_wg_nx_tunnel_prepare_stream(t, key);
} catch (...) { return -1; }

extern "C" int wg_nx_tunnel_add_port(WgNxTunnel *t, const char *key,
                                      unsigned short port, int udp) try {
    return impl_wg_nx_tunnel_add_port(t, key, port, udp);
} catch (...) { return -1; }

// There is no error channel for cleanup. Continuing could leave a live
// relay or a stale handle when the next provider acquires the SDK permit.
extern "C" void wg_nx_tunnel_deactivate_route(WgNxTunnel *t, const char *key) try {
    impl_wg_nx_tunnel_deactivate_route(t, key);
} catch (...) { std::terminate(); }

extern "C" void wg_nx_tunnel_destroy(WgNxTunnel *t) try {
    impl_wg_nx_tunnel_destroy(t);
} catch (...) { std::terminate(); }
