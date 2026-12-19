// The desktop test entry point uses the fork's actual directory + WGX route,
// with an in-memory backend. It is never selected by ar_ts_create.
#include "bridge.hpp"
#include "tailscale/TailscaleWgxRoute.hpp"

namespace {
using namespace artemis::tailscale;
class Fixture final : public IRemoteAccessProvider {
    PeerDirectory directory;
    std::shared_ptr<SimulatedWgxBackend> backend = std::make_shared<SimulatedWgxBackend>();
    TailscaleWgxRoute route{backend,
        [this](std::string_view id) { return directory.findByStableId(id); },
        [] { return std::make_pair(std::string("127.0.0.1"), Key32{1}); }};
public:
    std::string id() const override { return "tailscale"; }
    std::string name() const override { return "Tailscale"; }
    bool available() const override { return true; }
    std::string status() const override { return "Ready"; }
    std::string lastError() const override { return {}; }
    std::string localAddress() const override { return "127.0.0.1"; }
    bool start() override {
        Peer p;
        p.stableId = "fixture";
        p.addresses = {"127.0.0.2"};
        p.allowedIPs = {"127.0.1.0/24"};
        p.nodeKey = Key32{2};
        p.homeDerp = 7;
        return directory.replace({p});
    }
    void stop() override { route.stop(); directory.replace({}); }
    std::vector<RemoteAccessPeer> peers() const override {
        std::vector<RemoteAccessPeer> result;
        for (const auto& p : directory.snapshot())
            result.push_back({id(), p.stableId, "host", p.addresses.front(), true,
                              "derp-7", "windows", true, {47989}, p.allowedIPs});
        return result;
    }
    std::optional<RemoteRouteTarget> resolveRoute(std::string_view host) const override {
        return directory.resolveIPv4(host);
    }
    bool activateRoute(const RemoteRouteTarget& target) override {
        return route.start(target, nullptr);
    }
    bool prepareRouteForStreaming(const RemoteRouteTarget& target) override {
        return route.prepareForStreaming(target, nullptr);
    }
    bool ensureRoutePort(const RemoteRouteTarget& target, uint16_t local, uint16_t remote, bool udp) override {
        return local == remote && route.ensurePort(target, remote, udp, nullptr);
    }
    void deactivateRoute(const RemoteRouteTarget&) override { route.stop(); }
};
}
extern "C" TsHandle* ar_ts_fixture() noexcept {
    try { return new TsHandle{std::make_unique<Fixture>(), {}, {}}; }
    catch (...) { return nullptr; }
}
