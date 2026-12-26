// timed-udp.ps1 supplies the actual pinned SDK and common-c receive functions.
#include <assert.h>
#include <errno.h>
#include <stdbool.h>
#include <stdio.h>

typedef int SOCKET, socklen_t, ssize_t;
struct sockaddr;
struct pollfd { int fd, events; };
#define POLLIN 1
#define UDP_RECV_POLL_TIMEOUT_MS 100
#define LastSocketError() errno
static int outcomes[3], calls, prints, fast = -2, polls;
static bool bsdInit = true;
static char data[1400];
static int (*timedHook)(int, char *, int);

static int _socketGetFd(int fd) { return fd == 7 ? 99 : -1; }
static int _socketParseBsdResult(void *unused, int ret) {
    assert(!unused);
    if (ret >= 0) return ret;
    errno = -ret;
    return -1;
}
static int bsdRecvFrom(int fd, void *buf, size_t size, int flags,
                       struct sockaddr *src, socklen_t *len) {
    assert(fd == 99 && buf == data && size == sizeof(data) && !flags && !src && !len);
    assert(calls < 3);
    return outcomes[calls++];
}
static int pollSockets(struct pollfd *p, int count, int timeout) {
    assert(count == 1 && timeout == 100 && p->fd == 7 && p->events == POLLIN);
    return polls;
}
static int artemis_fast_udp_recv(int fd, char *buf, int size, int timeout) {
    assert(fd == 7 && buf == data && size == 1400 && timeout == 100);
    return fast;
}
// Count the historical SDK's debug writes without doing I/O.
#define fprintf(...) (++prints)
#include "old.h"
#include "receiver.h"
#undef fprintf

static void script(int first, int second, int third) {
    outcomes[0] = first;
    outcomes[1] = second;
    outcomes[2] = third;
    calls = 0;
}
static int media(void) { return recvUdpSocket(7, data, sizeof(data), false); }

int main(void) {
    timedHook = ariaTimedUdpRecv;
    for (int i = 0; i < 3000; ++i) {
        script(1040, 0, 0);
        assert(oldRecv(7, data, sizeof(data), 0, NULL, NULL) == 1040 && calls == 1);
    }
    assert(prints == 10);
    prints = 0;
    for (int i = 0; i < 3000; ++i) {
        script(1040, 0, 0);
        assert(media() == 1040 && calls == 1);
    }
    assert(!prints);
    script(-EAGAIN, -EAGAIN, -EAGAIN);
    assert(oldRecv(7, data, sizeof(data), 0, NULL, NULL) == -1 && calls == 3);
    script(-EAGAIN, -EINTR, 800);
    assert(media() == 0 && calls == 1);
    assert(media() == 0 && calls == 2);
    assert(media() == 800 && calls == 3);
    script(-ECONNREFUSED, 700, 0);
    assert(media() == 700 && calls == 2);
    script(-ETIMEDOUT, -EIO, -EIO);
    assert(media() == 0 && calls == 1);
    assert(media() == -1 && errno == EIO && calls == 2);
    bsdInit = false;
    assert(media() == 0 && errno == EAGAIN && calls == 3);
    bsdInit = true;
    script(-EINTR, -EAGAIN, 600);
    fast = 42;
    assert(media() == 42 && !calls);
    fast = -2;
    assert(recvUdpSocket(7, data, sizeof(data), true) == 0 && !calls);
    polls = 1;
    assert(recvUdpSocket(7, data, sizeof(data), true) == 600 && calls == 3);
    timedHook = NULL;
    script(-EAGAIN, 500, 0);
    assert(media() == 500 && calls == 2);
    script(-EAGAIN, -EAGAIN, -EAGAIN);
    assert(recvfrom(7, data, sizeof(data), 0, NULL, NULL) == -1 && calls == 3);
    puts("Timed UDP passed. 3000 successful reads, debug writes 10 -> 0. Consecutive empty attempts 3 -> 1.");
}
