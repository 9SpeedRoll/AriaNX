#include "Data.hpp"
#include "Singleton.hpp"
#include "Settings.hpp"
#include "client.h"
#include "errors.h"
#include <condition_variable>
#include <deque>
#include <functional>
#include <map>
#include <mutex>
#include <string>
#include <thread>
#include <utility>
#include <vector>

#pragma once

#include "remote_access/RemoteRouteLease.hpp"

template <typename T> struct GSResult {
  public:
    static GSResult success(T value) { return result(value, "", true); }

    static GSResult failure(std::string error) {
        return result(T(), error, false);
    }

    [[nodiscard]] bool isSuccess() const { return _isSuccess; }

    T value() const { return _value; }

    [[nodiscard]] std::string error() const { return _error; }

  private:
    static GSResult result(T value, const std::string& error, bool isSuccess) {
        GSResult result;
        result._value = value;
        result._error = error;
        result._isSuccess = isSuccess;
        return result;
    }

    T _value;
    std::string _error;
    bool _isSuccess = false;
};

template <class T>
using ServerCallback = const std::function<void(GSResult<T>)>;

//struct Host;

struct AppInfo {
    std::string name;
    int app_id;
    std::string app_uuid;
    int server_order = 0;
    bool input_only = false;
};

inline constexpr const char* ApolloRemoteInputUuid =
    "8CB5C136-DA67-4F99-B4A1-F9CD35005CF4";

using AppInfoList = std::vector<AppInfo>;

class GameStreamClient : public Singleton<GameStreamClient> {
  public:
    SERVER_DATA server_data(const std::string& address) const {
        SERVER_DATA copy;
        {
            std::lock_guard<std::mutex> lock(m_server_data_mutex);
            const auto it = m_server_data.find(address);
            if (it != m_server_data.end())
                copy = it->second;
        }
        return copy;
    }
    SERVER_DATA server_data(const Host& host) const {
        return server_data(active_address(host));
    }

    [[nodiscard]] std::string active_address(const Host& host) const;

    GameStreamClient();
    ~GameStreamClient();

    void start();
    void stop();

    static std::vector<std::string> host_addresses_for_find();
    static std::string external_address_for_mdns(const std::string& address = "");

    static bool can_find_host();
    static void find_hosts(ServerCallback<std::vector<Host>>& callback);
    static void cancel_find_hosts();

    static bool can_wake_up_host(const Host& host);
    static void wake_up_host(const Host& host, ServerCallback<bool>& callback);

    void connect(const std::string& address,
                 ServerCallback<SERVER_DATA>& callback);
    void connect(const Host& host, ServerCallback<SERVER_DATA>& callback);
    void pair(const std::string& address, const std::string& pin,
              ServerCallback<bool>& callback,
              const CancellationToken& cancellation = {});
    void pair(const Host& host, const std::string& pin,
              ServerCallback<bool>& callback,
              const CancellationToken& cancellation = {});
    void applist(const std::string& address,
                 ServerCallback<AppInfoList>& callback);
    void applist(const Host& host, ServerCallback<AppInfoList>& callback);
    void app_boxart(const std::string& address, int app_id,
                    ServerCallback<Data>& callback);
    void app_boxart(const Host& host, int app_id,
                    ServerCallback<Data>& callback);
    void start(const std::string& address, STREAM_CONFIGURATION config,
               int app_id, ServerCallback<STREAM_CONFIGURATION>& callback,
               const APOLLO_LAUNCH_OPTIONS& apolloOptions = {});
    void start(const Host& host, STREAM_CONFIGURATION config,
               int app_id, ServerCallback<STREAM_CONFIGURATION>& callback,
               const APOLLO_LAUNCH_OPTIONS& apolloOptions = {});
    void quit(const std::string& address, ServerCallback<bool>& callback);
    void quit(const Host& host, ServerCallback<bool>& callback);

    // Synchronous /cancel for process exit — async quit can be killed by
    // ThreadPool::shutdown before the HTTP request finishes.
    bool quitNow(const std::string& address);

  private:
    template <typename T, typename Worker>
    void with_cached_server_data(const std::string& address,
                                 const std::string& missingError,
                                 ServerCallback<T>& callback,
                                 Worker&& worker) {
        bool missing = false;
        {
            std::lock_guard<std::mutex> lock(m_server_data_mutex);
            missing = m_server_data.count(address) == 0;
        }
        if (missing) {
            callback(GSResult<T>::failure(missingError));
            return;
        }

        brls::async([this, address, callback,
                     worker = std::forward<Worker>(worker)]() mutable {
            worker(address, callback);
        });
    }

    // Copy a cached server record under the lock. The copy's internal
    // SERVER_INFORMATION pointers are rebound to its own strings by
    // SERVER_DATA's copy/move operators, so workers can use it safely while
    // the UI thread refreshes m_server_data.
    bool cached_server_snapshot(const std::string& address,
                                SERVER_DATA& out) const {
        std::lock_guard<std::mutex> lock(m_server_data_mutex);
        const auto it = m_server_data.find(address);
        if (it == m_server_data.end())
            return false;
        out = it->second;
        return true;
    }

    void cache_server_data(const std::string& address, const SERVER_DATA& data);
    void connect_to_addresses(const std::vector<std::string>& addresses,
                              const std::string& activeKey,
                              ServerCallback<SERVER_DATA>& callback);
    bool ensure_cached_route_active(const std::string& address);
    bool prepare_remote_route_for_stream(const std::string& address);
    void release_cancelled_pairing_connection(const std::string& address);

    struct BoxArtRequest {
        std::string address;
        int appId = 0;
        std::function<void(GSResult<Data>)> callback;
    };

    void enqueue_boxart_request(BoxArtRequest request);
    void clear_pending_boxart_requests();
    void stop_boxart_worker();
    void boxart_worker_loop();

    mutable std::mutex m_routes_mutex;
    mutable std::mutex m_server_data_mutex;
    std::map<std::string, SERVER_DATA> m_server_data;
    std::map<std::string, std::string> m_active_addresses;

    // Live tunnel routes, keyed the same way as m_active_addresses. A NetBird
    // session runs entirely through a local proxy, and pairing, the app list,
    // launch and the stream all use it -- so the lease has to live as long as
    // the connection does, not just the initial handshake.
    std::map<std::string, RemoteRouteLease> m_active_routes;
    std::mutex m_boxart_mutex;
    std::condition_variable m_boxart_cv;
    std::deque<BoxArtRequest> m_boxart_queue;
    std::thread m_boxart_worker;
    bool m_boxart_stopping = false;
    STREAM_CONFIGURATION m_config;
};
