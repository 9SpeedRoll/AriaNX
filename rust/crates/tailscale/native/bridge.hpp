#pragma once
#include "IRemoteAccessProvider.hpp"
#include <memory>

struct TsHandle {
    std::unique_ptr<IRemoteAccessProvider> provider;
    std::vector<RemoteAccessPeer> snapshot;
    std::optional<RemoteRouteTarget> active;
};
