#include "NetBirdPorts.hpp"
#include <cassert>

int main() {
    using artemis::host::parse_host_address;
    using artemis::remote::netbirdRouteKey;
    using artemis::remote::netbirdRtspUrl;
    assert(netbirdRouteKey(parse_host_address("100.64.2.5")) == "100.64.2.5");
    assert(netbirdRouteKey(parse_host_address("100.64.2.5:47989")) == "100.64.2.5");
    assert(netbirdRouteKey(parse_host_address("100.64.2.5:48989")) == "100.64.2.5:48989");
    unsigned short port = 0;
    assert(netbirdRtspUrl("rtspenc://[2001:db8::1]:49010/stream?x=2", port) ==
           "rtspenc://127.0.0.1:48010/stream?x=2");
    assert(port == 49010);
    assert(netbirdRtspUrl("rtsp://192.168.1.5:55000", port) == "rtsp://127.0.0.1:48010");
    assert(port == 55000);
    assert(netbirdRtspUrl("rtspru://pc.local/session", port) == "rtspru://127.0.0.1:48010/session");
    assert(port == 0);

    // Foundation Sunshine & standard Sunshine port derivation for default and custom bases.
    const auto defaultTcp = artemis::remote::gameStreamTcpPorts();
    assert(defaultTcp[0] == 47989 && defaultTcp[1] == 47984 && defaultTcp[2] == 48010);
    const auto defaultUdp = artemis::remote::gameStreamUdpPorts();
    assert(defaultUdp[0] == 47998 && defaultUdp[1] == 48000 &&
           defaultUdp[2] == 47999 && defaultUdp[3] == 48001 &&
           defaultUdp[4] == 48002 && defaultUdp[5] == 48010);

    const auto customTcp = artemis::remote::gameStreamTcpPorts(48989);
    assert(customTcp[0] == 48989 && customTcp[1] == 48984 && customTcp[2] == 49010);
    const auto customUdp = artemis::remote::gameStreamUdpPorts(48989);
    assert(customUdp[0] == 48998 && customUdp[1] == 49000 &&
           customUdp[2] == 48999 && customUdp[3] == 49001 &&
           customUdp[4] == 49002 && customUdp[5] == 49010);

    std::string host;
    std::uint16_t httpPort = 0;
    artemis::remote::splitTargetHostPort("100.64.0.10", host, httpPort);
    assert(host == "100.64.0.10" && httpPort == 47989);
    artemis::remote::splitTargetHostPort("100.64.0.10:48989", host, httpPort);
    assert(host == "100.64.0.10" && httpPort == 48989);
    artemis::remote::splitTargetHostPort("100.64.0.10:99999", host, httpPort);
    assert(host == "100.64.0.10:99999" && httpPort == 47989);
}
