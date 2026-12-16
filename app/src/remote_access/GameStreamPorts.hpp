#pragma once

#include <array>
#include <charconv>
#include <cstdint>
#include <optional>
#include <string>
#include <string_view>

namespace artemis::remote {

// GameStream / Sunshine / Foundation Sunshine port layout derived from the
// configured HTTP base port (default 47989). Foundation Sunshine uses offset
// +12 (default 48001) for mic traffic while standard Sunshine/Moonlight uses
// +13 (default 48002); forwarding both retains full compatibility with both.
inline constexpr std::uint16_t kDefaultHttpPort = 47989;
inline constexpr std::uint16_t kDefaultHttpsPort = 47984;
inline constexpr std::uint16_t kDefaultVideoPort = 47998;
inline constexpr std::uint16_t kDefaultControlPort = 47999;
inline constexpr std::uint16_t kDefaultAudioPort = 48000;
inline constexpr std::uint16_t kDefaultMicPort = 48001;
inline constexpr std::uint16_t kDefaultSecondaryUdpPort = 48002;
inline constexpr std::uint16_t kDefaultRtspPort = 48010;

inline constexpr std::uint16_t offsetGameStreamPort(
    std::uint16_t baseHttpPort, std::uint16_t defaultPort) noexcept {
    if (baseHttpPort == 0)
        baseHttpPort = kDefaultHttpPort;
    const int port = static_cast<int>(baseHttpPort) +
                     static_cast<int>(defaultPort) -
                     static_cast<int>(kDefaultHttpPort);
    return (port > 0 && port <= 65535) ? static_cast<std::uint16_t>(port)
                                       : defaultPort;
}

inline constexpr std::array<std::uint16_t, 3>
gameStreamTcpPorts(std::uint16_t baseHttpPort = kDefaultHttpPort) noexcept {
    if (baseHttpPort == 0)
        baseHttpPort = kDefaultHttpPort;
    return {
        baseHttpPort,
        offsetGameStreamPort(baseHttpPort, kDefaultHttpsPort),
        offsetGameStreamPort(baseHttpPort, kDefaultRtspPort),
    };
}

inline constexpr std::array<std::uint16_t, 6>
gameStreamUdpPorts(std::uint16_t baseHttpPort = kDefaultHttpPort) noexcept {
    if (baseHttpPort == 0)
        baseHttpPort = kDefaultHttpPort;
    return {
        offsetGameStreamPort(baseHttpPort, kDefaultVideoPort),
        offsetGameStreamPort(baseHttpPort, kDefaultAudioPort),
        offsetGameStreamPort(baseHttpPort, kDefaultControlPort),
        offsetGameStreamPort(baseHttpPort, kDefaultMicPort),
        offsetGameStreamPort(baseHttpPort, kDefaultSecondaryUdpPort),
        offsetGameStreamPort(baseHttpPort, kDefaultRtspPort),
    };
}

// Distinguishes multiple GameStream instances on the same overlay IP while
// keeping default-port keys identical to bare IPv4 addresses.
inline std::string routeTargetKey(std::string_view host,
                                  std::optional<std::uint16_t> port) {
    if (!port || *port == 0 || *port == kDefaultHttpPort)
        return std::string(host);
    return std::string(host) + ":" + std::to_string(*port);
}

// Splits an IPv4-or-IPv4:port route target. Malformed ports leave `hostOut`
// equal to the full input so downstream literal-IPv4 validation fails closed.
inline void splitTargetHostPort(std::string_view target, std::string& hostOut,
                                std::uint16_t& httpPortOut) {
    httpPortOut = kDefaultHttpPort;
    const auto colon = target.find(':');
    if (colon == std::string_view::npos ||
        target.find(':', colon + 1) != std::string_view::npos) {
        hostOut.assign(target);
        return;
    }
    const auto portView = target.substr(colon + 1);
    if (portView.empty()) {
        hostOut.assign(target);
        return;
    }
    unsigned int parsed = 0;
    const auto [ptr, ec] = std::from_chars(
        portView.data(), portView.data() + portView.size(), parsed);
    if (ec != std::errc{} || ptr != portView.data() + portView.size() ||
        parsed == 0 || parsed > 65535) {
        hostOut.assign(target);
        return;
    }
    hostOut.assign(target.substr(0, colon));
    httpPortOut = static_cast<std::uint16_t>(parsed);
}

} // namespace artemis::remote
