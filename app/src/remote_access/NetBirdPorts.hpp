#pragma once

#include "GameStreamPorts.hpp"
#include "../features/host/HostAddressParse.hpp"

namespace artemis::remote {

// Distinguish multiple GameStream instances on one authenticated mesh IP.
inline std::string netbirdRouteKey(const host::ParsedHostAddress& parsed) {
    return routeTargetKey(parsed.host, parsed.port);
}

inline std::string netbirdRtspUrl(const std::string& url, unsigned short& remotePort) {
    remotePort = 0;
    const auto scheme = url.find("://");
    if (scheme == std::string::npos)
        return url;
    const auto start = scheme + 3;
    const auto end = url.find_first_of("/?#", start);
    const auto authority = url.substr(start, end - start);
    remotePort = host::parse_host_address(authority).port.value_or(0);
    return url.substr(0, start) + "127.0.0.1:48010" +
           (end == std::string::npos ? "" : url.substr(end));
}

} // namespace artemis::remote
