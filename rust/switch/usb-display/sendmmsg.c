// Batched nonblocking loopback UDP delivery and socket-buffer readback for
// Aria Link on Switch. Matches tailscale/udp.c's Horizon 7.0+ sendmmsg pattern.
#include <arpa/inet.h>
#include <errno.h>
#include <netinet/in.h>
#include <stddef.h>
#include <stdint.h>
#include <sys/socket.h>
#include <switch/runtime/hosversion.h>

// Return the accepted prefix in [0..=count]. Never retry that prefix on a short write.
// Return 0 on EAGAIN/EWOULDBLOCK/EINTR with zero accepted (matching tailscale/udp.c)
// or -1 if sendmmsg is unavailable/failed; caller falls back to send_to() for the
// remaining suffix to allow VideoRecv to drain and record exact per-datagram errno.
int artemis_usb_sendmmsg(int fd, uint16_t port, const uint8_t *const *ptrs,
                         const size_t *lens, size_t count) {
    if (count == 0 || count > 16 || !ptrs || !lens || hosversionBefore(7, 0, 0))
        return -1;
    struct sockaddr_in dst = {0};
    dst.sin_len = sizeof(dst);
    dst.sin_family = AF_INET;
    dst.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    dst.sin_port = htons(port);
    struct mmsghdr msgs[16] = {0};
    struct iovec vec[16];
    for (size_t i = 0; i < count; ++i) {
        if (!ptrs[i] && lens[i] > 0)
            return -1;
        vec[i].iov_base = (void *)(uintptr_t)ptrs[i];
        vec[i].iov_len = lens[i];
        msgs[i].msg_hdr.msg_iov = &vec[i];
        msgs[i].msg_hdr.msg_iovlen = 1;
        msgs[i].msg_hdr.msg_name = &dst;
        msgs[i].msg_hdr.msg_namelen = sizeof(dst);
    }
    int n = sendmmsg(fd, msgs, (unsigned int)count, MSG_DONTWAIT);
    if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR))
        return 0;
    if (n < 0 || (size_t)n > count)
        return -1;
    return n;
}

uint32_t artemis_usb_sockbuf(int fd, int send_buf) {
    int val = 0;
    socklen_t len = sizeof(val);
    int opt = send_buf ? SO_SNDBUF : SO_RCVBUF;
    if (getsockopt(fd, SOL_SOCKET, opt, &val, &len) != 0 || len != sizeof(val) || val < 0)
        return 0;
    return (uint32_t)val;
}
