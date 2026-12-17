#include "GameStreamClient.hpp"

#include "remote_access/GameStreamPorts.hpp"
#include "remote_access/RemoteAccessManager.hpp"
#include "remote_access/RemoteRouting.hpp"
#include "remote_access/NetBirdPorts.hpp"
#include "Settings.hpp"
#include "WakeOnLanManager.hpp"
#include "features/host/HostAddressParse.hpp"
#include "features/input/ControllerTopology.hpp"
#include "host/HostIdentityProbe.hpp"
#include <borealis.hpp>
#include <algorithm>
#include <atomic>
#include <chrono>
#include <thread>
#include <vector>

#include <curl/curl.h>
#include <libretro-common/retro_timers.h>
#include <cstring>

#if defined(_WIN32)
#include <winsock2.h>
#include <ws2tcpip.h>
#else
#include <arpa/inet.h>
#include <netinet/in.h>
#include <sys/socket.h>
#include <unistd.h>
#endif

#include <fmt/core.h>

#if defined(__linux) || defined(__APPLE__)
#include <net/if.h>
#include <sys/ioctl.h>
#endif

#if defined(__SWITCH__)
#include <switch.h>

// TODO: Remove when presented in LibNX
struct ipv6_mreq {
	struct in6_addr ipv6mr_multiaddr;
	unsigned int    ipv6mr_interface;
};
#endif

#if defined(PLATFORM_PSV)
#include <psp2/net/netctl.h>
#endif

#ifndef MULTICAST_DISABLED
extern "C" {
#include <mdns.h>
}
#endif

using namespace brls;

#if defined(__SWITCH__) && defined(ENABLE_NETBIRD)
extern "C" bool netbird_recovering(void);
#endif

namespace {
std::string host_key(const Host& host) {
    if (is_usable_mac(host.mac)) {
        return "mac:" + host.mac;
    }
    if (!host.address.empty()) {
        return "address:" + host.address;
    }
    if (!host.remoteAddress.empty()) {
        return "remote:" + host.remoteAddress;
    }
    return "hostname:" + host.hostname;
}

void merge_discovered_host(std::vector<Host>& hosts, const Host& host) {
    auto it = std::find_if(hosts.begin(), hosts.end(), [host](const Host& existing) {
        return hosts_match(existing, host);
    });

    if (it == hosts.end()) {
        hosts.push_back(host);
        return;
    }

    if (!host.address.empty()) {
        it->address = host.address;
    }
    if (!host.remoteAddress.empty()) {
        it->remoteAddress = host.remoteAddress;
    }
    if (!host.hostname.empty()) {
        it->hostname = host.hostname;
    }
    if (is_usable_mac(host.mac)) {
        it->mac = host.mac;
    }
}

bool is_ipv4_address(const std::string& address) {
    if (address.empty()) {
        return false;
    }

    in_addr parsed{};
    return inet_pton(AF_INET, address.c_str(), &parsed) == 1;
}

std::string strip_ipv4_port(const std::string& address) {
    const auto firstColon = address.find(':');
    if (firstColon == std::string::npos) {
        return address;
    }
    if (address.find(':', firstColon + 1) != std::string::npos) {
        return address;
    }
    return address.substr(0, firstColon);
}

std::string ipv4_port_suffix(const std::string& address) {
    const auto firstColon = address.find(':');
    if (firstColon == std::string::npos) {
        return "";
    }
    if (address.find(':', firstColon + 1) != std::string::npos) {
        return "";
    }
    return address.substr(firstColon);
}

// Called only on GameStream workers, before acquiring or reusing a proxy.
bool wait_for_netbird(const std::string& address) {
#if defined(__SWITCH__) && defined(ENABLE_NETBIRD)
    auto& manager = RemoteAccessManager::instance();
    if (manager.activeProviderId() != "netbird" || !netbird_recovering())
        return true;
    auto* provider = manager.provider("netbird");
    if (!provider || !provider->resolveRoute(artemis::host::parse_host_address(address).host))
        return true;
    const auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(15);
    while (netbird_recovering()) {
        if (manager.activeProviderId() != "netbird" ||
            std::chrono::steady_clock::now() >= deadline)
            return false;
        std::this_thread::sleep_for(std::chrono::milliseconds(100));
    }
#endif
    return true;
}

bool connect_to_addresses_sync(const std::vector<std::string>& addresses,
                               std::string& connectedAddress,
                               SERVER_DATA& connectedServer,
                               std::string& error,
                               RemoteRouteLease& lease) {
    if (std::none_of(addresses.begin(), addresses.end(),
                     [](const std::string& address) {
                         return !address.empty();
                     })) {
        error = "Address is Empty";
        return false;
    }

    error = "Address is Empty";
    connectedAddress.clear();
    connectedServer = SERVER_DATA{};

    for (const auto& address : addresses) {
        if (address.empty()) {
            continue;
        }

        // Addresses are tried in priority order, so a reachable LAN address wins
        // before any tunnel route is ever considered.
        if (!wait_for_netbird(address)) {
            error = "NetBird is reconnecting. Check the Wi-Fi connection.";
            continue;
        }
        RemoteRouteLease candidateLease =
            artemis::remote::acquireRouteFor(address);
        if (candidateLease.refused()) {
            // The address named a known tunnel peer but the provider could
            // not build the packet path (no DERP relay, no proxy). Dialing
            // the overlay address directly would blackhole into a minute-long
            // TCP timeout, so fail fast with the provider's reason instead.
            error = artemis::remote::routeRefusalReason(candidateLease);
            if (error.empty())
                error = "Tunnel route refused";
            artemis::remote::logConnectionResult(candidateLease, address,
                                                 false, error);
            continue;
        }
        const std::string dialAddress =
            artemis::remote::connectAddressFor(candidateLease, address);

        artemis::remote::logConnectionAttempt(candidateLease, address,
                                               dialAddress);

        SERVER_DATA serverData{};
        serverData.netbirdProxy = candidateLease.isActive() &&
                                  candidateLease.providerId() == "netbird";
        int status = gs_init(&serverData, dialAddress);
#if defined(__SWITCH__) && defined(ENABLE_NETBIRD)
        if (status != GS_OK && serverData.netbirdProxy && netbird_recovering() &&
            wait_for_netbird(address) && candidateLease.isStillActive()) {
            serverData = SERVER_DATA{};
            serverData.netbirdProxy = true;
            status = gs_init(&serverData, dialAddress);
        }
#endif
        const std::string connectError =
            status == GS_OK ? std::string{} : gs_error();
        artemis::remote::logConnectionResult(candidateLease, dialAddress,
                                             status == GS_OK, connectError);
        if (status == GS_OK) {
            // Keep the real address as the host's identity; only the transport
            // is loopback. The cached SERVER_DATA already carries the proxied
            // address for subsequent requests.
            connectedAddress = address;
            connectedServer = serverData;
            lease = std::move(candidateLease);
            return true;
        }

        error = connectError;
        if (serverData.netbirdProxy) {
            if (error.find("127.0.0.1") != std::string::npos)
                error = "NetBird could not reach " + address;
            continue;
        }
        if (auto identity = artemis::host::probePunktfunkIdentity(address);
            identity && identity->kind == artemis::host::HostKind::Punktfunk) {
            error = artemis::host::punktfunkGameStreamRequiredError();
        }
    }

    return false;
}

constexpr int WAKE_POLL_ATTEMPTS = 20;
constexpr auto WAKE_POLL_INTERVAL = std::chrono::seconds(1);

#if defined(__linux) || defined(__APPLE__)
bool copy_interface_name(struct ifreq& request, const char* interfaceName) {
    if (interfaceName == nullptr || interfaceName[0] == '\0') {
        return false;
    }

    std::memset(&request, 0, sizeof(request));
    std::strncpy(request.ifr_name, interfaceName, IFNAMSIZ - 1);
    request.ifr_name[IFNAMSIZ - 1] = '\0';
    return true;
}

uint32_t get_ipv4_address_for_interface(int fd, const char* interfaceName) {
    struct ifreq flagsRequest;
    if (!copy_interface_name(flagsRequest, interfaceName)) {
        return 0;
    }

    if (ioctl(fd, SIOCGIFFLAGS, &flagsRequest) != 0) {
        return 0;
    }

    if ((flagsRequest.ifr_flags & IFF_UP) == 0 ||
        (flagsRequest.ifr_flags & IFF_LOOPBACK) != 0) {
        return 0;
    }

    struct ifreq addressRequest;
    if (!copy_interface_name(addressRequest, interfaceName)) {
        return 0;
    }

    addressRequest.ifr_addr.sa_family = AF_INET;
    if (ioctl(fd, SIOCGIFADDR, &addressRequest) != 0) {
        return 0;
    }

    return reinterpret_cast<struct sockaddr_in*>(&addressRequest.ifr_addr)
        ->sin_addr.s_addr;
}

uint32_t get_first_non_loopback_ipv4_address(
    int fd, const char* const* preferredInterfaces,
    size_t preferredInterfaceCount) {
    if (preferredInterfaces != nullptr) {
        for (size_t i = 0; i < preferredInterfaceCount; i++) {
            uint32_t address =
                get_ipv4_address_for_interface(fd, preferredInterfaces[i]);
            if (address != 0) {
                return address;
            }
        }
    }

    struct ifconf interfaceConfig;
    char interfaceBuffer[4096];
    std::memset(&interfaceConfig, 0, sizeof(interfaceConfig));
    std::memset(interfaceBuffer, 0, sizeof(interfaceBuffer));

    interfaceConfig.ifc_len = sizeof(interfaceBuffer);
    interfaceConfig.ifc_buf = interfaceBuffer;
    if (ioctl(fd, SIOCGIFCONF, &interfaceConfig) != 0) {
        return 0;
    }

    for (char* cursor = interfaceBuffer;
         cursor + sizeof(struct ifreq) <=
         interfaceBuffer + interfaceConfig.ifc_len;
         cursor += sizeof(struct ifreq)) {
        const struct ifreq* entry =
            reinterpret_cast<const struct ifreq*>(cursor);
        uint32_t address = get_ipv4_address_for_interface(fd, entry->ifr_name);
        if (address != 0) {
            return address;
        }
    }

    return 0;
}
#endif
}

GameStreamClient::GameStreamClient() { start(); }

GameStreamClient::~GameStreamClient() { stop_boxart_worker(); }

void GameStreamClient::start() {}

void GameStreamClient::stop() {
    stop_boxart_worker();
#ifndef MULTICAST_DISABLED
    cancel_find_hosts();
#endif
}

void GameStreamClient::enqueue_boxart_request(BoxArtRequest request) {
    std::lock_guard<std::mutex> lock(m_boxart_mutex);
    if (m_boxart_stopping)
        return;
    if (!m_boxart_worker.joinable()) {
        m_boxart_worker = std::thread(&GameStreamClient::boxart_worker_loop, this);
    }
    m_boxart_queue.push_back(std::move(request));
    m_boxart_cv.notify_one();
}

void GameStreamClient::clear_pending_boxart_requests() {
    std::deque<BoxArtRequest> dropped;
    {
        std::lock_guard<std::mutex> lock(m_boxart_mutex);
        dropped.swap(m_boxart_queue);
    }
    // Invoke dropped callbacks with failure on the UI thread so any
    // ASYNC_RETAIN tokens held by AppCell are cleanly released.
    if (!dropped.empty()) {
        auto pending = std::make_shared<std::deque<BoxArtRequest>>(
            std::move(dropped));
        brls::sync([pending] {
            for (auto& req : *pending) {
                if (req.callback)
                    req.callback(GSResult<Data>::failure("Box art cancelled"));
            }
        });
    }
}

void GameStreamClient::stop_boxart_worker() {
    std::deque<BoxArtRequest> dropped;
    {
        std::lock_guard<std::mutex> lock(m_boxart_mutex);
        m_boxart_stopping = true;
        dropped.swap(m_boxart_queue);
    }
    m_boxart_cv.notify_all();
    if (m_boxart_worker.joinable())
        m_boxart_worker.join();
}

void GameStreamClient::boxart_worker_loop() {
    for (;;) {
        BoxArtRequest req;
        {
            std::unique_lock<std::mutex> lock(m_boxart_mutex);
            m_boxart_cv.wait(lock, [this] {
                return m_boxart_stopping || !m_boxart_queue.empty();
            });
            if (m_boxart_stopping)
                return;
            req = std::move(m_boxart_queue.front());
            m_boxart_queue.pop_front();
        }

        Data data;
        int status = GS_IO_ERROR;
        std::string error = "Firstly call connect() & pair()...";
        SERVER_DATA serverCopy;
        if (cached_server_snapshot(req.address, serverCopy)) {
            if (ensure_cached_route_active(req.address)) {
                status = gs_app_boxart(&serverCopy, req.appId, &data);
                if (status != GS_OK)
                    error = gs_error();
            } else {
                error = gs_error();
            }
        }

        auto cb = std::move(req.callback);
        brls::sync([cb = std::move(cb), data = std::move(data), status,
                    error = std::move(error)]() {
            if (!cb)
                return;
            if (status == GS_OK) {
                cb(GSResult<Data>::success(data));
            } else {
                cb(GSResult<Data>::failure(error));
            }
        });
    }
}

static uint32_t get_my_ip_address() {
    uint32_t address = 0;
#if defined(PLATFORM_ANDROID)
    int fd = socket(AF_INET, SOCK_DGRAM, 0);
    if (fd < 0) {
        return 0;
    }

    const char* preferredInterfaces[] = {"wlan0", "eth0"};
    address = get_first_non_loopback_ipv4_address(
        fd, preferredInterfaces,
        sizeof(preferredInterfaces) / sizeof(preferredInterfaces[0]));
    close(fd);
#elif defined(__linux)
    int fd = socket(AF_INET, SOCK_DGRAM, 0);
    if (fd < 0) {
        return 0;
    }

    address = get_first_non_loopback_ipv4_address(fd, nullptr, 0);
    close(fd);
#elif defined(PLATFORM_IOS) || defined(PLATFORM_TVOS) || defined(PLATFORM_VISIONOS)
    int fd = socket(AF_INET, SOCK_DGRAM, 0);
    if (fd < 0) {
        return 0;
    }

    address = get_ipv4_address_for_interface(fd, "en0");
    close(fd);
#elif defined(__APPLE__)
    int fd = socket(AF_INET, SOCK_DGRAM, 0);
    if (fd < 0) {
        return 0;
    }

    address = get_first_non_loopback_ipv4_address(fd, nullptr, 0);
    close(fd);
#elif defined(__SWITCH__)
    nifmGetCurrentIpAddress(&address);
#elif defined(PLATFORM_PSV)
    SceNetCtlInfo info{};
    const int result =
        sceNetCtlInetGetInfo(SCE_NETCTL_INFO_GET_IP_ADDRESS, &info);
    if (result < 0) {
        Logger::warning(
            "Vita host discovery could not obtain the local IP address: 0x{:08x}",
            static_cast<uint32_t>(result));
        return 0;
    }

    in_addr parsedAddress{};
    if (inet_pton(AF_INET, info.ip_address, &parsedAddress) != 1) {
        Logger::warning("Vita host discovery received an invalid local IP address: {}",
                        info.ip_address);
        return 0;
    }
    Logger::info("Vita host discovery local address: {}", info.ip_address);
    address = parsedAddress.s_addr;
#endif
    return address;
}

std::vector<std::string> GameStreamClient::host_addresses_for_find() {
    std::vector<std::string> addresses;

    uint32_t address = get_my_ip_address();
    bool isSucceed = address != 0;

    if (isSucceed) {
        uint32_t a = address & 0xFF;
        uint32_t b = (address >> 8) & 0xFF;
        uint32_t c = (address >> 16) & 0xFF;
        uint32_t d = (address >> 24) & 0xFF;

        for (int i = 0; i < 256; i++) {
            if (i == d) {
                continue;
            }
            addresses.push_back(std::to_string(a) + "." + std::to_string(b) +
                                "." + std::to_string(c) + "." +
                                std::to_string(i));
        }
    }
    return addresses;
}

std::string GameStreamClient::external_address_for_mdns(const std::string& address) {
    const auto localAddress = strip_ipv4_port(address);
    if (!localAddress.empty() && !is_ipv4_address(localAddress)) {
        return "";
    }

    unsigned int wanAddress = 0;
    const int err =
        LiFindExternalAddressIP4("stun.moonlight-stream.org", 3478, &wanAddress);
    if (err != 0) {
        Logger::error("Failed to get remote IPv4 address over STUN: {}", err);
        return "";
    }

    in_addr externalAddr{};
    externalAddr.s_addr = wanAddress;

    char addressBuffer[INET_ADDRSTRLEN] = {};
    if (inet_ntop(AF_INET, &externalAddr, addressBuffer, sizeof(addressBuffer)) == nullptr) {
        Logger::error("Failed to format remote IPv4 address returned by STUN");
        return "";
    }

    std::string externalAddress = addressBuffer;
    const auto portSuffix = ipv4_port_suffix(address);
    if (!portSuffix.empty()) {
        externalAddress += portSuffix;
    }

    return externalAddress;
}

bool GameStreamClient::can_find_host() {
#if defined(PLATFORM_IOS) || defined(PLATFORM_TVOS) || defined(PLATFORM_VISIONOS)
    return true;
#else
    return get_my_ip_address() != 0;
#endif
}

#ifndef MULTICAST_DISABLED
static std::atomic_uint64_t findHostsGeneration = 0;

struct MdnsSearchContext {
    std::string foundHost;
};

std::string get_ip_str(const struct sockaddr *addr)
{
    char addrStr[INET6_ADDRSTRLEN];
    if (addr->sa_family == AF_INET) {
        inet_ntop(addr->sa_family, &((struct sockaddr_in*)addr)->sin_addr, addrStr, sizeof(addrStr));
        unsigned short port = htons(((struct sockaddr_in*)addr)->sin_port);
        return fmt::format("{}", addrStr);
    }
    else {
        struct sockaddr_in6* sin6 = (struct sockaddr_in6*)addr;
        inet_ntop(addr->sa_family, &sin6->sin6_addr, addrStr, sizeof(addrStr));
        unsigned short port = ntohs(((struct sockaddr_in6*)addr)->sin6_port);
        if (sin6->sin6_scope_id != 0) {
            // Link-local addresses with scope IDs are special
            return fmt::format("{}{}", addrStr, sin6->sin6_scope_id);
        }
        else {
            return fmt::format("{}", addrStr);
        }
    }
}

static int mdns_discovery_callback(int sock, const struct sockaddr* from, size_t addrlen,
                                   mdns_entry_type_t entry, uint16_t query_id, uint16_t type,
                                   uint16_t rclass, uint32_t ttl, const void* data, size_t size,
                                   size_t offset, size_t length, size_t record_offset,
                                   size_t record_length, void* user_data)
{
    auto* context = static_cast<MdnsSearchContext*>(user_data);
    if (type == MDNS_RECORDTYPE_A) {
        context->foundHost = get_ip_str(from);
    }
    return 0;
}

void GameStreamClient::find_hosts(ServerCallback<std::vector<Host>>& callback) {
    const uint64_t generation = ++findHostsGeneration;
    brls::async([callback, generation] {
        auto isCancelled = [generation]() {
            return generation != findHostsGeneration.load();
        };

        std::vector<Host> foundHosts;
        MdnsSearchContext searchContext;
        size_t capacity = 2048;
        std::vector<uint8_t> buffer(capacity);
        size_t records;

        int sock = mdns_socket_open_ipv4(nullptr);
        if (sock < 0) {
            brls::sync([callback, generation] {
                if (generation != findHostsGeneration.load()) {
                    return;
                }

                callback(GSResult<std::vector<Host>>::failure(
                    "add_host/search_error"_i18n));
            });
            return;
        }

        auto closeSocket = [&sock]() {
            if (sock >= 0) {
                mdns_socket_close(sock);
                sock = -1;
            }
        };

        if (isCancelled()) {
            closeSocket();
            return;
        }

        if (mdns_query_send(sock, MDNS_RECORDTYPE_PTR,
                        MDNS_STRING_CONST("_nvstream._tcp.local"),
                        buffer.data(), capacity, 0)) {
            closeSocket();
            brls::sync([callback, generation] {
                if (generation != findHostsGeneration.load()) {
                    return;
                }

                callback(GSResult<std::vector<Host>>::failure(
                        "error/unknown_error"_i18n));
            });
            return;
        }

        int empty_cnt = 0;
        while (!isCancelled()) {
            searchContext.foundHost.clear();
            records = mdns_query_recv(sock, buffer.data(), capacity, mdns_discovery_callback, &searchContext, 0);
            if (isCancelled()) {
                break;
            }

            if (records == 0) {
                empty_cnt++;
            } else {
                empty_cnt = 0;

                if (searchContext.foundHost.empty()) {
                    continue;
                }

                SERVER_DATA server_data;

                int status = gs_init(&server_data, searchContext.foundHost);
                if (status == GS_OK) {
                    Host host;
                    host.address = searchContext.foundHost;
                    // Local mDNS results should not trigger remote STUN lookups.
                    host.remoteAddress.clear();
                    host.hostname = server_data.hostname;
                    host.mac = server_data.mac;
                    merge_discovered_host(foundHosts, host);

                    auto hostsSnapshot = foundHosts;

                    brls::sync([callback, hostsSnapshot, generation] {
                        if (generation != findHostsGeneration.load()) {
                            return;
                        }

                        callback(GSResult<std::vector<Host>>::success(hostsSnapshot));
                    });
                }
            }
            // wait 30sec after last receive
            if (empty_cnt >= 10) {
                break;
            }

            retro_sleep(500);
        }

        closeSocket();

        if (isCancelled()) {
            return;
        }

        if (foundHosts.empty()) {
            brls::sync([callback, generation] {
                if (generation != findHostsGeneration.load()) {
                    return;
                }

                callback(GSResult<std::vector<Host>>::failure(
                    "discovery_manager/no_host"_i18n));
            });
        }
    });
}

void GameStreamClient::cancel_find_hosts() {
    ++findHostsGeneration;
}
#endif

bool GameStreamClient::can_wake_up_host(const Host& host) {
    return WakeOnLanManager::can_wake_up_host(host);
}

void GameStreamClient::wake_up_host(const Host& host,
                                    ServerCallback<bool>& callback) {
    brls::async([host, callback] {
        auto result = WakeOnLanManager::wake_up_host(host);
        if (!result.isSuccess()) {
            brls::sync([callback, result] { callback(result); });
            return;
        }

        // Re-send the magic packet once every poll so a sleeping host still on
        // its way up is not missed if the first packet was dropped on the wire.
        constexpr int kWakeResendEveryPoll = 5;

        std::string connectedAddress;
        std::string error;
        SERVER_DATA connectedServer{};

        for (int attempt = 0; attempt < WAKE_POLL_ATTEMPTS; attempt++) {
            if (attempt > 0 && attempt % kWakeResendEveryPoll == 0) {
                WakeOnLanManager::wake_up_host(host);
            }
            RemoteRouteLease lease;
            if (connect_to_addresses_sync(host.connection_addresses(),
                                          connectedAddress, connectedServer,
                                          error, lease)) {
                auto& client = GameStreamClient::instance();
                client.cache_server_data(connectedAddress, connectedServer);
                RemoteRouteLease displaced;
                {
                    std::lock_guard<std::mutex> lock(client.m_routes_mutex);
                    client.m_active_addresses[host_key(host)] = connectedAddress;
                    auto& slot = client.m_active_routes[host_key(host)];
                    displaced = std::move(slot);
                    slot = std::move(lease);
                }

                brls::sync([callback] {
                    callback(GSResult<bool>::success(true));
                });
                return;
            }

            if (attempt + 1 < WAKE_POLL_ATTEMPTS) {
                std::this_thread::sleep_for(WAKE_POLL_INTERVAL);
            }
        }

        brls::sync([callback, error] {
            callback(GSResult<bool>::failure(
                error.empty() ? "Host did not come online after wake signal"
                              : error));
        });
    });
}

void GameStreamClient::cache_server_data(const std::string& address,
                                         const SERVER_DATA& data) {
    {
        std::lock_guard<std::mutex> lock(m_server_data_mutex);
        m_server_data[address] = data;
    }
    if (is_usable_mac(data.mac)) {
        std::lock_guard<std::mutex> lock(m_routes_mutex);
        m_active_addresses["mac:" + data.mac] = address;
    }
}

void GameStreamClient::connect_to_addresses(
    const std::vector<std::string>& addresses, const std::string& activeKey,
    ServerCallback<SERVER_DATA>& callback) {
    clear_pending_boxart_requests();
    if (std::none_of(addresses.begin(), addresses.end(),
                     [](const std::string& address) {
                         return !address.empty();
                     })) {
        callback(GSResult<SERVER_DATA>::failure("Address is Empty"));
        return;
    }

    brls::async([this, addresses, activeKey, callback] {
        std::string connectedAddress;
        std::string error;
        SERVER_DATA connectedServer{};
        // Held here until ownership moves to m_active_routes below; if the
        // connect fails the lease destructs and stops the proxy.
        auto lease = std::make_shared<RemoteRouteLease>();
        connect_to_addresses_sync(addresses, connectedAddress, connectedServer,
                                  error, *lease);

        brls::sync([this, callback, activeKey, connectedAddress,
                    connectedServer, error, lease] {
            if (connectedAddress.empty()) {
                callback(GSResult<SERVER_DATA>::failure(error));
                return;
            }

            cache_server_data(connectedAddress, connectedServer);
            RemoteRouteLease displaced;
            if (!activeKey.empty()) {
                std::lock_guard<std::mutex> lock(m_routes_mutex);
                m_active_addresses[activeKey] = connectedAddress;
                // Keep the proxy up for the whole session. Assigning over an
                // existing entry releases the previous peer's route, which is
                // what makes switching hosts work.
                auto& slot = m_active_routes[activeKey];
                displaced = std::move(slot);
                slot = std::move(*lease);
            }
            if (displaced.isActive()) {
                auto oldLease =
                    std::make_shared<RemoteRouteLease>(std::move(displaced));
                brls::async([oldLease] { oldLease->release(); });
            }

            callback(GSResult<SERVER_DATA>::success(
                server_data(connectedAddress)));
        });
    });
}

void GameStreamClient::connect(const std::string& address,
                               ServerCallback<SERVER_DATA>& callback) {
    connect_to_addresses({address}, "address:" + address, callback);
}

bool GameStreamClient::ensure_cached_route_active(const std::string& address) {
    SERVER_DATA server;
    if (!cached_server_snapshot(address, server))
        return false;
    const bool proxied = server.netbirdProxy || server.address == "127.0.0.1";
    if (!proxied)
        return true;
    if (server.netbirdProxy && !wait_for_netbird(address)) {
        gs_set_error("NetBird is reconnecting. Check the Wi-Fi connection.");
        return false;
    }

    const auto parsed = artemis::host::parse_host_address(address);
    if (parsed.host.empty())
        return false;
    const std::string targetKey =
        artemis::remote::routeTargetKey(parsed.host, parsed.port);

    {
        std::lock_guard<std::mutex> lock(m_routes_mutex);
        const auto existing = std::find_if(
            m_active_routes.begin(), m_active_routes.end(),
            [&targetKey](const auto& entry) {
                return entry.second.targetAddress() == targetKey &&
                       entry.second.isStillActive();
            });
        if (existing != m_active_routes.end())
            return true;
    }

    // Exclusive providers (NetBird, Tailscale, WireGuard) retire the previous
    // loopback proxy whenever another host tab or probe activates a different
    // route. Re-acquire the tunnel route transparently instead of dialing a
    // closed 127.0.0.1:<port> socket.
    RemoteRouteLease refreshed = artemis::remote::acquireRouteFor(address);
    if (!refreshed.isActive()) {
        std::string reason = artemis::remote::routeRefusalReason(refreshed);
        if (reason.empty())
            reason = "Remote access route is not active";
        gs_set_error(reason);
        return false;
    }

    const bool isNetbird = refreshed.providerId() == "netbird";
    if (server.remoteHttpsPort != 0) {
        const std::uint16_t localHttps =
            isNetbird ? artemis::remote::kDefaultHttpsPort
                      : server.remoteHttpsPort;
        RemoteAccessManager::instance().ensureActiveRoutePort(
            localHttps, server.remoteHttpsPort, false);
    }
    if (server.remoteRtspPort != 0) {
        const std::uint16_t localRtsp =
            isNetbird ? artemis::remote::kDefaultRtspPort
                      : server.remoteRtspPort;
        RemoteAccessManager::instance().ensureActiveRoutePort(
            localRtsp, server.remoteRtspPort, false);
    }

    RemoteRouteLease displaced;
    {
        std::lock_guard<std::mutex> lock(m_routes_mutex);
        auto& slot = m_active_routes["address:" + address];
        displaced = std::move(slot);
        slot = std::move(refreshed);
    }
    displaced.release();
    return true;
}

bool GameStreamClient::prepare_remote_route_for_stream(
    const std::string& address) {
    const auto parsed = artemis::host::parse_host_address(address);
    if (parsed.host.empty())
        return true;

    SERVER_DATA cached;
    const bool haveCached = cached_server_snapshot(address, cached);
    const bool proxied =
        haveCached && (cached.netbirdProxy || cached.address == "127.0.0.1");
    if (proxied && !ensure_cached_route_active(address))
        return false;

    const std::string targetKey =
        artemis::remote::routeTargetKey(parsed.host, parsed.port);
    std::string providerId;
    std::string peerId;
    std::string targetAddress;
    {
        std::lock_guard<std::mutex> lock(m_routes_mutex);
        const auto route = std::find_if(
            m_active_routes.begin(), m_active_routes.end(),
            [&targetKey, &parsed](const auto& entry) {
                const auto& lease = entry.second;
                return lease.isStillActive() &&
                       (lease.targetAddress() == targetKey ||
                        lease.targetAddress() == parsed.host);
            });
        if (route != m_active_routes.end()) {
            providerId = route->second.providerId();
            peerId = route->second.peerId();
            targetAddress = route->second.targetAddress();
        }
    }
    if (!providerId.empty()) {
        if (!RemoteAccessManager::instance().prepareRouteForStreaming(
                providerId, peerId, targetAddress))
            return false;
        if (haveCached && !cached.netbirdProxy &&
            cached.remoteRtspPort != 0) {
            RemoteAccessManager::instance().ensureActiveRoutePort(
                cached.remoteRtspPort, cached.remoteRtspPort, true);
        }
        return true;
    }
    return !proxied;
}

std::string GameStreamClient::active_address(const Host& host) const {
    std::lock_guard<std::mutex> lock(m_routes_mutex);
    if (const auto it = m_active_addresses.find(host_key(host));
        it != m_active_addresses.end() && !it->second.empty()) {
        return it->second;
    }

    return host.preferred_address();
}

void GameStreamClient::connect(const Host& host,
                               ServerCallback<SERVER_DATA>& callback) {
    connect_to_addresses(host.connection_addresses(), host_key(host), callback);
}

void GameStreamClient::pair(const std::string& address, const std::string& pin,
                            ServerCallback<bool>& callback,
                            const CancellationToken& cancellation) {
    with_cached_server_data<bool>(
        address, "Firstly call connect()...", callback,
        [this, pin, cancellation](const std::string& cachedAddress,
                                  ServerCallback<bool>& callback) {
            SERVER_DATA serverData;
            if (!cached_server_snapshot(cachedAddress, serverData)) {
                brls::sync([callback] {
                    callback(GSResult<bool>::failure(
                        "Firstly call connect() & pair()..."));
                });
                return;
            }
            int status = ensure_cached_route_active(cachedAddress)
                             ? gs_pair(&serverData, pin.c_str(), cancellation)
                             : GS_IO_ERROR;
            if (!cancellation.tryComplete()) {
                // Cancellation may win just after gs_pair's final check. Undo
                // a completed server-side pairing before releasing its route.
                if (status == GS_OK) {
                    gs_unpair(&serverData);
                    serverData.paired = false;
                }
                status = GS_CANCELLED;
                gs_set_error("Pairing cancelled");
            }
            {
                std::lock_guard<std::mutex> lock(m_server_data_mutex);
                const auto it = m_server_data.find(cachedAddress);
                if (it != m_server_data.end())
                    it->second.paired = serverData.paired;
            }
            const std::string error = status == GS_OK ? std::string{} : gs_error();
            {
                const char* dialed = serverData.serverInfo.address;
                artemis::remote::logProxiedPairingResult(
                    dialed ? std::string(dialed) : std::string{},
                    status == GS_OK, error);
            }

            brls::sync([this, callback, status, error, cachedAddress,
                        cancellation] {
                if (cancellation.isCancellationRequested()) {
                    release_cancelled_pairing_connection(cachedAddress);
                }
                if (status == GS_OK) {
                    callback(GSResult<bool>::success(true));
                } else {
                    callback(GSResult<bool>::failure(error));
                }
            });
        });
}

void GameStreamClient::pair(const Host& host, const std::string& pin,
                            ServerCallback<bool>& callback,
                            const CancellationToken& cancellation) {
    pair(active_address(host), pin, callback, cancellation);
}

void GameStreamClient::release_cancelled_pairing_connection(
    const std::string& address) {
    std::vector<RemoteRouteLease> releasedRoutes;
    {
        std::lock_guard<std::mutex> lock(m_routes_mutex);
        for (auto route = m_active_routes.begin(); route != m_active_routes.end();) {
            const auto active = m_active_addresses.find(route->first);
            if (active != m_active_addresses.end() && active->second == address) {
                releasedRoutes.push_back(std::move(route->second));
                route = m_active_routes.erase(route);
            } else {
                ++route;
            }
        }
        std::erase_if(m_active_addresses, [&address](const auto& entry) {
            return entry.second == address;
        });
    }
    {
        std::lock_guard<std::mutex> lock(m_server_data_mutex);
        m_server_data.erase(address);
    }

    // Provider teardown may join a relay thread. Keep that work off the UI
    // thread while the moved leases retain deterministic ownership.
    if (!releasedRoutes.empty()) {
        auto routes = std::make_shared<std::vector<RemoteRouteLease>>(
            std::move(releasedRoutes));
        brls::async([routes] {
            routes->clear();
        });
    }
}

void GameStreamClient::applist(const std::string& address,
                               ServerCallback<AppInfoList>& callback) {
    with_cached_server_data<AppInfoList>(
        address, "Firstly call connect() & pair()...", callback,
        [this](const std::string& cachedAddress,
               ServerCallback<AppInfoList>& callback) {
            PAPP_LIST list = nullptr;
            SERVER_DATA serverData;
            if (!cached_server_snapshot(cachedAddress, serverData)) {
                brls::sync([callback] {
                    callback(GSResult<AppInfoList>::failure(
                        "Firstly call connect() & pair()..."));
                });
                return;
            }

            int status = ensure_cached_route_active(cachedAddress)
                             ? gs_applist(&serverData, &list)
                             : GS_IO_ERROR;
            if (status != GS_OK) {
                brls::sync([callback, error = gs_error()] {
                    callback(GSResult<AppInfoList>::failure(error));
                });
                return;
            }

            AppInfoList app_list;

            while (list) {
                PAPP_LIST current = list;
                std::string name = current->name ? current->name : "";
                int id = list->id;
                AppInfo info;
                info.name = name;
                info.app_id = id;
                info.app_uuid = current->uuid ? current->uuid : "";
                info.server_order = current->server_order;
                info.input_only = info.app_uuid == ApolloRemoteInputUuid;
                app_list.push_back(info);
                list = list->next;
                free(current->name);
                free(current->uuid);
                free(current);
            }

            brls::sync([app_list, callback] {
                callback(GSResult<AppInfoList>::success(app_list));
            });
        });
}

void GameStreamClient::applist(const Host& host,
                               ServerCallback<AppInfoList>& callback) {
    applist(active_address(host), callback);
}

void GameStreamClient::app_boxart(const std::string& address, int app_id,
                                  ServerCallback<Data>& callback) {
    bool cached = false;
    {
        std::lock_guard<std::mutex> lock(m_server_data_mutex);
        cached = m_server_data.count(address) != 0;
    }
    if (!cached) {
        callback(GSResult<Data>::failure("Firstly call connect() & pair()..."));
        return;
    }
    // Serialize boxart downloads off the shared brls::async pool so opening a
    // large library never floods the VPN loopback proxy or blocks app launch.
    enqueue_boxart_request(BoxArtRequest{address, app_id, callback});
}

void GameStreamClient::app_boxart(const Host& host, int app_id,
                                  ServerCallback<Data>& callback) {
    app_boxart(active_address(host), app_id, callback);
}

void GameStreamClient::start(const std::string& address,
                             STREAM_CONFIGURATION config, int app_id,
                             ServerCallback<STREAM_CONFIGURATION>& callback,
                             const APOLLO_LAUNCH_OPTIONS& apolloOptions) {
    // Drop queued box art downloads so stream launch gets immediate priority on
    // the VPN tunnel.
    clear_pending_boxart_requests();
    m_config = config;

    const int reportedControllers = Application::getPlatform()
                                        ->getInputManager()
                                        ->getControllersConnectedCount();
    const int gamepadMask = static_cast<int>(
        artemis::input::launchControllerMask(reportedControllers));
    Logger::info("Advertising GameStream controller bitmap 0x{:X} for {} "
                 "connected controller(s)",
                 gamepadMask,
                 artemis::input::clampControllerCount(reportedControllers));

    with_cached_server_data<STREAM_CONFIGURATION>(
        address, "Firstly call connect() & pair()...", callback,
        [this, app_id, apolloOptions, gamepadMask](const std::string& cachedAddress,
                       ServerCallback<STREAM_CONFIGURATION>& callback) {
            SERVER_DATA serverData;
            if (!cached_server_snapshot(cachedAddress, serverData)) {
                brls::sync([callback] {
                    callback(GSResult<STREAM_CONFIGURATION>::failure(
                        "Firstly call connect() & pair()..."));
                });
                return;
            }
            int status = ensure_cached_route_active(cachedAddress)
                             ? gs_start_app(&serverData,
                                            &m_config, app_id,
                                            Settings::instance().sops(),
                                            Settings::instance().play_audio(),
                                            gamepadMask, &apolloOptions)
                             : GS_IO_ERROR;

            if (status == GS_OK) {
                // gs_start_app mutates the cached record: persist the fields
                // the stream and later reconnects rely on.
                std::lock_guard<std::mutex> lock(m_server_data_mutex);
                const auto it = m_server_data.find(cachedAddress);
                if (it != m_server_data.end()) {
                    it->second.currentGame = serverData.currentGame;
                    it->second.remoteRtspPort = serverData.remoteRtspPort;
                    it->second.serverInfo.rtspSessionUrl =
                        serverData.serverInfo.rtspSessionUrl;
                }
            }
            if (status == GS_OK &&
                !prepare_remote_route_for_stream(cachedAddress)) {
                gs_set_error("Remote access UDP relay could not start");
                status = GS_IO_ERROR;
            }

            auto result = status == GS_OK
                ? GSResult<STREAM_CONFIGURATION>::success(m_config)
                : GSResult<STREAM_CONFIGURATION>::failure(gs_error());
            brls::sync([callback, result] { callback(result); });
        });
}

void GameStreamClient::start(const Host& host, STREAM_CONFIGURATION config,
                             int app_id,
                             ServerCallback<STREAM_CONFIGURATION>& callback,
                             const APOLLO_LAUNCH_OPTIONS& apolloOptions) {
    start(active_address(host), config, app_id, callback, apolloOptions);
}

void GameStreamClient::quit(const std::string& address,
                            ServerCallback<bool>& callback) {
    with_cached_server_data<bool>(
        address, "Firstly call connect() & pair()...", callback,
        [this](const std::string& cachedAddress, ServerCallback<bool>& callback) {
            if (!ensure_cached_route_active(cachedAddress)) {
                brls::sync([callback, error = gs_error()] {
                    callback(GSResult<bool>::failure(error));
                });
                return;
            }
            SERVER_DATA server_data;
            if (!cached_server_snapshot(cachedAddress, server_data)) {
                brls::sync([callback] {
                    callback(GSResult<bool>::failure(
                        "Firstly call connect() & pair()..."));
                });
                return;
            }

            const auto result = gs_quit_app(&server_data) == GS_OK
                ? GSResult<bool>::success(true)
                : GSResult<bool>::failure(gs_error());
            brls::sync([callback, result] { callback(result); });
        });
}

void GameStreamClient::quit(const Host& host,
                            ServerCallback<bool>& callback) {
    quit(active_address(host), callback);
}

bool GameStreamClient::quitNow(const std::string& address) {
    SERVER_DATA server_data;
    if (!cached_server_snapshot(address, server_data)) {
        brls::Logger::warning(
            "GameStreamClient: quitNow skipped, no cached server for {}",
            address.c_str());
        return false;
    }

    // Process exit is synchronous. Never wait for Wi-Fi recovery here.
#if defined(__SWITCH__) && defined(ENABLE_NETBIRD)
    if (server_data.netbirdProxy && netbird_recovering())
        return false;
#endif
    if (!ensure_cached_route_active(address)) {
        brls::Logger::warning(
            "GameStreamClient: quitNow failed to re-activate route for {}: {}",
            address.c_str(), gs_error().c_str());
        return false;
    }

    const int status = gs_quit_app(&server_data);
    if (status != GS_OK) {
        brls::Logger::warning(
            "GameStreamClient: quitNow failed for {}: {}", address.c_str(),
            gs_error().c_str());
        return false;
    }

    brls::Logger::info("GameStreamClient: quitNow cancelled host app on {}",
                       address.c_str());
    return true;
}
