#include <cstddef>
#include <cstdint>
#include <cstring>

#if defined(__SWITCH__) && defined(ENABLE_NETBIRD)
#include <switch.h>

extern "C" bool netbird_is_ready(void);
extern "C" int netbird_fast_udp_tx(uint16_t local_port, const void* data, size_t len);

namespace {

constexpr size_t kMaxChannels = 4;
constexpr size_t kRingSlots = 512;
constexpr size_t kSlotBytes = 2048;

struct FastUdpSlot {
    uint16_t len;
    uint8_t data[kSlotBytes];
};

struct FastUdpChannel {
    Mutex mu;
    CondVar cv;
    bool initialized = false;
    bool active = false;
    int fd = -1;
    uint16_t portNet = 0;
    uint32_t head = 0;
    uint32_t tail = 0;
    FastUdpSlot* ring = nullptr;
};

Mutex g_tableMutex;
bool g_tableInit = false;
FastUdpChannel g_channels[kMaxChannels];
uint32_t g_fastPush = 0;
uint32_t g_fastPop = 0;
uint32_t g_fastDrop = 0;

void ensureInit() {
    if (!g_tableInit) {
        mutexInit(&g_tableMutex);
        for (auto& ch : g_channels) {
            mutexInit(&ch.mu);
            condvarInit(&ch.cv);
            ch.initialized = true;
        }
        g_tableInit = true;
    }
}

} // namespace

extern "C" {

void artemis_fast_udp_register(int fd, uint16_t port_net) {
    if (fd < 0 || port_net == 0 || !netbird_is_ready())
        return;
    ensureInit();
    mutexLock(&g_tableMutex);
    FastUdpChannel* target = nullptr;
    for (auto& ch : g_channels) {
        if (ch.active && ch.fd == fd) {
            target = &ch;
            break;
        }
    }
    if (!target) {
        for (auto& ch : g_channels) {
            if (!ch.active) {
                target = &ch;
                break;
            }
        }
    }
    if (target) {
        mutexLock(&target->mu);
        if (!target->ring)
            target->ring = new FastUdpSlot[kRingSlots];
        target->fd = fd;
        target->portNet = port_net;
        target->head = 0;
        target->tail = 0;
        target->active = true;
        mutexUnlock(&target->mu);
    }
    mutexUnlock(&g_tableMutex);
}

void artemis_fast_udp_unregister(int fd) {
    if (fd < 0 || !g_tableInit)
        return;
    mutexLock(&g_tableMutex);
    for (auto& ch : g_channels) {
        if (ch.active && ch.fd == fd) {
            mutexLock(&ch.mu);
            ch.active = false;
            ch.fd = -1;
            ch.portNet = 0;
            ch.head = ch.tail = 0;
            condvarWakeAll(&ch.cv);
            mutexUnlock(&ch.mu);
            break;
        }
    }
    mutexUnlock(&g_tableMutex);
}

int artemis_fast_udp_push(uint16_t client_port_net, const void* data, size_t len) {
    if (client_port_net == 0 || !data || len == 0 || len > kSlotBytes || !g_tableInit)
        return 0;
    for (auto& ch : g_channels) {
        if (!ch.active || ch.portNet != client_port_net)
            continue;
        mutexLock(&ch.mu);
        if (!ch.active || ch.portNet != client_port_net || !ch.ring) {
            mutexUnlock(&ch.mu);
            continue;
        }
        if (ch.head - ch.tail >= kRingSlots) {
            // Never block the WireGuard receive thread; drop the oldest unread packet.
            ch.tail++;
            __atomic_fetch_add(&g_fastDrop, 1, __ATOMIC_RELAXED);
        }
        FastUdpSlot& slot = ch.ring[ch.head & (kRingSlots - 1)];
        slot.len = static_cast<uint16_t>(len);
        std::memcpy(slot.data, data, len);
        ch.head++;
        __atomic_fetch_add(&g_fastPush, 1, __ATOMIC_RELAXED);
        condvarWakeOne(&ch.cv);
        mutexUnlock(&ch.mu);
        return 1;
    }
    return 0;
}

int artemis_fast_udp_recv(int fd, char* buf, int size, int timeout_ms) {
    if (fd < 0 || !buf || size <= 0 || !g_tableInit)
        return -2;
    FastUdpChannel* target = nullptr;
    for (auto& ch : g_channels) {
        if (ch.active && ch.fd == fd) {
            target = &ch;
            break;
        }
    }
    if (!target)
        return -2;

    mutexLock(&target->mu);
    if (!target->active || target->fd != fd || !target->ring) {
        mutexUnlock(&target->mu);
        return -2;
    }
    if (target->head == target->tail) {
        const u64 timeoutNs =
            timeout_ms > 0 ? static_cast<u64>(timeout_ms) * 1000000ULL : 100000000ULL;
        condvarWaitTimeout(&target->cv, &target->mu, timeoutNs);
    }
    if (!target->active || target->fd != fd) {
        mutexUnlock(&target->mu);
        return 0;
    }
    if (target->head == target->tail) {
        mutexUnlock(&target->mu);
        return 0;
    }
    const FastUdpSlot& slot = target->ring[target->tail & (kRingSlots - 1)];
    const int n = slot.len <= static_cast<uint16_t>(size) ? static_cast<int>(slot.len) : size;
    std::memcpy(buf, slot.data, static_cast<size_t>(n));
    target->tail++;
    __atomic_fetch_add(&g_fastPop, 1, __ATOMIC_RELAXED);
    mutexUnlock(&target->mu);
    return n;
}

void artemis_fast_udp_stats(unsigned* active_out, unsigned* push_out,
                            unsigned* pop_out, unsigned* drop_out) {
    unsigned act = 0;
    if (g_tableInit) {
        for (const auto& ch : g_channels) {
            if (ch.active)
                act++;
        }
    }
    if (active_out) *active_out = act;
    if (push_out) *push_out = __atomic_exchange_n(&g_fastPush, 0, __ATOMIC_RELAXED);
    if (pop_out) *pop_out = __atomic_exchange_n(&g_fastPop, 0, __ATOMIC_RELAXED);
    if (drop_out) *drop_out = __atomic_exchange_n(&g_fastDrop, 0, __ATOMIC_RELAXED);
}

static unsigned g_enetTxCount = 0;
static unsigned g_enetTxUs = 0;
static unsigned g_enetTxMaxUs = 0;

void artemis_fast_udp_enet_tx_stats(unsigned* cnt_out, unsigned* ms_out, unsigned* max_ms_out) {
    if (cnt_out) *cnt_out = __atomic_exchange_n(&g_enetTxCount, 0, __ATOMIC_RELAXED);
    if (ms_out) *ms_out = __atomic_exchange_n(&g_enetTxUs, 0, __ATOMIC_RELAXED) / 1000u;
    if (max_ms_out) *max_ms_out = __atomic_exchange_n(&g_enetTxMaxUs, 0, __ATOMIC_RELAXED) / 1000u;
}

int artemis_fast_udp_enet_send(int fd, uint16_t local_port, const void* data, size_t len) {
    if (fd < 0 || !data || len == 0 || !netbird_is_ready())
        return -2;
    artemis_fast_udp_register(fd, local_port);
    const u64 t0 = armGetSystemTick();
    const int ok = netbird_fast_udp_tx(local_port, data, len);
    const unsigned dt = static_cast<unsigned>((armGetSystemTick() - t0) * 10ULL / 192ULL);
    __atomic_fetch_add(&g_enetTxCount, 1, __ATOMIC_RELAXED);
    __atomic_fetch_add(&g_enetTxUs, dt, __ATOMIC_RELAXED);
    unsigned cur = __atomic_load_n(&g_enetTxMaxUs, __ATOMIC_RELAXED);
    while (dt > cur &&
           !__atomic_compare_exchange_n(&g_enetTxMaxUs, &cur, dt, true,
                                        __ATOMIC_RELAXED, __ATOMIC_RELAXED)) {
    }
    if (ok)
        return static_cast<int>(len);
    return -2;
}

int artemis_fast_udp_enet_recv(int fd, char* buf, int size) {
    if (fd < 0 || !buf || size <= 0 || !g_tableInit)
        return -2;
    FastUdpChannel* target = nullptr;
    for (auto& ch : g_channels) {
        if (ch.active && ch.fd == fd) {
            target = &ch;
            break;
        }
    }
    if (!target)
        return -2;
    mutexLock(&target->mu);
    if (!target->active || target->fd != fd || !target->ring) {
        mutexUnlock(&target->mu);
        return -2;
    }
    if (target->head == target->tail) {
        mutexUnlock(&target->mu);
        return 0;
    }
    const FastUdpSlot& slot = target->ring[target->tail & (kRingSlots - 1)];
    const int n = slot.len <= static_cast<uint16_t>(size) ? static_cast<int>(slot.len) : size;
    std::memcpy(buf, slot.data, static_cast<size_t>(n));
    target->tail++;
    __atomic_fetch_add(&g_fastPop, 1, __ATOMIC_RELAXED);
    mutexUnlock(&target->mu);
    return n;
}

int artemis_fast_udp_enet_wait(int fd, uint32_t* condition, uint32_t timeout_ms) {
    if (fd < 0 || !condition || !g_tableInit)
        return -2;
    FastUdpChannel* target = nullptr;
    for (auto& ch : g_channels) {
        if (ch.active && ch.fd == fd) {
            target = &ch;
            break;
        }
    }
    if (!target)
        return -2;
    const uint32_t want = *condition;
    uint32_t ready = 0;
    if (want & 1u) // ENET_SOCKET_WAIT_SEND
        ready |= 1u;
    if (want & 2u) { // ENET_SOCKET_WAIT_RECEIVE
        mutexLock(&target->mu);
        if (target->active && target->fd == fd) {
            if (target->head == target->tail && timeout_ms > 0 && ready == 0) {
                condvarWaitTimeout(&target->cv, &target->mu,
                                   static_cast<u64>(timeout_ms) * 1000000ULL);
            }
            if (target->active && target->fd == fd && target->head != target->tail)
                ready |= 2u;
        }
        mutexUnlock(&target->mu);
    }
    *condition = ready;
    return 0;
}

} // extern "C"

#else

extern "C" {
void artemis_fast_udp_register(int, uint16_t) {}
void artemis_fast_udp_unregister(int) {}
int artemis_fast_udp_push(uint16_t, const void*, size_t) { return 0; }
int artemis_fast_udp_recv(int, char*, int, int) { return -2; }
void artemis_fast_udp_stats(unsigned* a, unsigned* p, unsigned* o, unsigned* d) {
    if (a) *a = 0;
    if (p) *p = 0;
    if (o) *o = 0;
    if (d) *d = 0;
}
int artemis_fast_udp_enet_send(int, uint16_t, const void*, size_t) { return -2; }
int artemis_fast_udp_enet_recv(int, char*, int) { return -2; }
int artemis_fast_udp_enet_wait(int, uint32_t*, uint32_t) { return -2; }
} // extern "C"

#endif
