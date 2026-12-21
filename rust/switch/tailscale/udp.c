// Built-in client only. Allow the tunnel socket to absorb a large burst
// without assuming that libnx granted the requested receive buffer.
#include <sys/socket.h>
#include <stdint.h>
#include <poll.h>
#include <errno.h>

// Keep the pollfd layout and event constants in the Switch SDK.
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
