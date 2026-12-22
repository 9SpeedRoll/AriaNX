// Built-in client only. Allow the tunnel socket to absorb a large burst
// without assuming that libnx granted the requested receive buffer.
#include <sys/socket.h>
#include <stdint.h>
#include <poll.h>
#include <errno.h>
#include <netinet/in.h>
#include <arpa/inet.h>
#include <time.h>
#include <string.h>
#include <switch/runtime/hosversion.h>
#include <switch/kernel/svc.h>
#include <switch/result.h>

// Strong references pull the Rust queue into built-in Tailscale builds.
// Moonlight's weak hooks are absent in other builds.
extern const void *tsnx_video_open(uint16_t port, uint16_t client);
extern int tsnx_video_read(const void *, uint8_t *, int, int);
extern void tsnx_video_close(const void *);
extern const void *tsnx_pipe_open(uint16_t, uint8_t);
extern int tsnx_pipe_send(const void *, const uint8_t *, size_t);
extern int tsnx_pipe_wait(const void *, uint32_t);
extern void *tsnx_rtsp_start(uint16_t, const void *, size_t);
extern int tsnx_rtsp_read(void *, void *, size_t, uint32_t);
extern void tsnx_rtsp_close(void *);

void *ariaRtspStart(uint16_t port, const void *data, size_t len) {
    return tsnx_rtsp_start(port, data, len);
}
int ariaRtspRead(void *client, void *data, size_t len, uint32_t ms) {
    return tsnx_rtsp_read(client, data, len, ms);
}
void ariaRtspClose(void *client) { tsnx_rtsp_close(client); }

void *ariaPipeOpen(uint16_t port, uint8_t kind) {
    return (void *)tsnx_pipe_open(port, kind);
}
int ariaPipeSend(const void *q, const void *data, size_t len) {
    return tsnx_pipe_send(q, data, len);
}
int ariaPipeWait(const void *q, uint32_t ms) {
    return tsnx_pipe_wait(q, ms);
}

void *ariaInboxOpen(int fd, uint16_t port) {
    struct sockaddr_in local = {0};
    socklen_t len = sizeof(local);
    if (getsockname(fd, (struct sockaddr *)&local, &len) != 0 ||
        len != sizeof(local) || local.sin_family != AF_INET) return NULL;
    return (void *)tsnx_video_open(port, ntohs(local.sin_port));
}
int ariaInboxRead(const void *q, char *data, int len, int timeout) {
    return tsnx_video_read(q, (uint8_t *)data, len, timeout);
}
void ariaInboxClose(const void *q) { tsnx_video_close(q); }

// Only the tunnel worker and its control sender call this. Keep their priority.
// Prefer the second available core (UI prefers first, decoder prefers last)
// without pinning it there. Return the effective mask, even on setup failure.
uint32_t artemis_tsnx_worker_cores(void) {
    u64 allowed = 0, mask = 0;
    s32 preferred = -1;
    if (R_SUCCEEDED(svcGetInfo(&allowed, InfoType_CoreMask, CUR_PROCESS_HANDLE, 0)) &&
        allowed <= UINT32_MAX && (allowed & (allowed - 1))) {
        u32 other = (u32)allowed & ((u32)allowed - 1);
        svcSetThreadCoreMask(CUR_THREAD_HANDLE, __builtin_ctz(other), (u32)allowed);
    }
    return R_SUCCEEDED(svcGetThreadCoreMask(&preferred, &mask, CUR_THREAD_HANDLE)) ? (u32)mask : 0;
}

// Wait on the tunnel itself, bounded by the existing control/loopback tick.
int artemis_tsnx_wait_udp(int fd) {
    struct pollfd p = {fd, POLLIN, 0};
    int rc = poll(&p, 1, 1);
    if (rc == 0) return 0;
    return rc > 0 && (p.revents & POLLIN) ? 1 : -1;
}

// Reuse the worker's scratch buffer. Each slot has an IPv4 address, network
// order port, native u16 length and payload. No wait to fill the batch.
int artemis_tsnx_batch(int fd, uint8_t *buf, size_t size) {
    enum { count = 16, stride = 2048, header = 8 };
    if (size < count * stride || hosversionBefore(7, 0, 0)) return -1;
    struct mmsghdr msgs[count] = {0};
    struct sockaddr_in src[count] = {0};
    struct iovec vec[count];
    struct timespec timeout = {0};
    for (int i = 0; i < count; ++i) {
        vec[i].iov_base = buf + i * stride + header;
        vec[i].iov_len = stride - header;
        msgs[i].msg_hdr.msg_iov = &vec[i];
        msgs[i].msg_hdr.msg_iovlen = 1;
        msgs[i].msg_hdr.msg_name = &src[i];
        msgs[i].msg_hdr.msg_namelen = sizeof(src[i]);
    }
    int n = recvmmsg(fd, msgs, count, MSG_DONTWAIT, &timeout);
    if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR)) return 0;
    if (n < 0 || n > count) return -1;
    for (int i = 0; i < n; ++i) {
        uint8_t *slot = buf + i * stride;
        uint16_t len = src[i].sin_family == AF_INET && msgs[i].msg_len >= 0 &&
            msgs[i].msg_len <= stride - header && !(msgs[i].msg_hdr.msg_flags & MSG_TRUNC)
            ? (uint16_t)msgs[i].msg_len : UINT16_MAX;
        memcpy(slot, &src[i].sin_addr, 4);
        memcpy(slot + 4, &src[i].sin_port, 2);
        memcpy(slot + 6, &len, 2);
    }
    return n;
}

// Return the accepted prefix. Never retry that prefix on a short write.
int artemis_tsnx_forward(int fd, uint16_t port, uint8_t *data, size_t bytes,
                         const uint32_t *lengths, size_t count) {
    if (count > 16 || hosversionBefore(7, 0, 0)) return -1;
    struct sockaddr_in dst = {0};
    dst.sin_len = sizeof(dst);
    dst.sin_family = AF_INET;
    dst.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    dst.sin_port = htons(port);
    struct mmsghdr msgs[16] = {0};
    struct iovec vec[16];
    for (size_t i = 0; i < count; ++i) {
        if (lengths[i] > bytes) return -1;
        vec[i].iov_base = data;
        vec[i].iov_len = lengths[i];
        msgs[i].msg_hdr.msg_iov = &vec[i];
        msgs[i].msg_hdr.msg_iovlen = 1;
        msgs[i].msg_hdr.msg_name = &dst;
        msgs[i].msg_hdr.msg_namelen = sizeof(dst);
        data += lengths[i];
        bytes -= lengths[i];
    }
    int n = sendmmsg(fd, msgs, count, MSG_DONTWAIT);
    if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR)) return 0;
    return n;
}

// Keep the pollfd layout and event constants in the Switch SDK.
// Snapshot the loopback listeners in one nonblocking IPC. A negative result
// sends the caller back through the individual checked polls.
int64_t artemis_tsnx_listener_mask(const int *fds, size_t count) {
    struct pollfd entries[32];
    if (count > 32) return -1;
    for (size_t i = 0; i < count; ++i)
        entries[i] = (struct pollfd){fds[i], POLLIN, 0};
    if (poll(entries, count, 0) < 0) return -1;
    uint32_t bits = 0;
    for (size_t i = 0; i < count; ++i) {
        if (entries[i].revents & POLLIN) bits |= UINT32_C(1) << i;
    }
    return bits;
}

int artemis_tsnx_readable(int fd) {
    struct pollfd p = {fd, POLLIN, 0};
    int rc = poll(&p, 1, 0);
    if (rc < 0) return errno == EINTR ? 0 : -1;
    if (p.revents & POLLIN) return 1; // drain data before a simultaneous FIN
    return p.revents & (POLLERR | POLLHUP | POLLNVAL) ? -1 : 0;
}

static int receive_size(int fd) {
    int bytes = 0;
    socklen_t len = sizeof bytes;
    if (getsockopt(fd, SOL_SOCKET, SO_RCVBUF, &bytes, &len) || len != sizeof bytes)
        return -1;
    return bytes;
}

int artemis_tsnx_rcvbuf(int fd) {
    int actual = receive_size(fd);
    const int kib[] = {512, 384, 256, 192, 160, 128, 96, 64};
    for (unsigned i = 0; i < sizeof kib / sizeof kib[0]; ++i) {
        int bytes = kib[i] * 1024;
        if (actual >= bytes) break;
        if (setsockopt(fd, SOL_SOCKET, SO_RCVBUF, &bytes, sizeof bytes) == 0) {
            // Stop even if the kernel clamped the request. Never shrink a
            // successfully enlarged buffer by retrying a smaller value.
            return receive_size(fd);
        }
    }
    return receive_size(fd);
}
