#include <assert.h>
#include <errno.h>
#include <stdbool.h>
static bool enabled = true;
bool artemis_adaptive_buffer(void) {
    return enabled;
}
#include <sys/socket.h>
#define SOCKET int
#define RCV_BUFFER_SIZE_MIN 32767
#define RCV_BUFFER_SIZE_STEP 16384
#define LastSocketError() errno
static int calls, limit, selected, failure;
static int mock(int fd, int level, int opt, const char* data, int len) {
    assert(fd == 7 && level == SOL_SOCKET && opt == SO_RCVBUF && len == sizeof(int));
    calls++;
    int value = *(const int*)data;
    if (value > limit) {
        errno = failure;
        return -1;
    }
    selected = value;
    return 0;
}
#define setsockopt mock
#include "../deps/receive-buffer.h"
int main(void) {
    failure = ENOBUFS;
    for (int request = 8192; request < 4 * 1024 * 1024; request += 15713) {
        for (limit = 0; limit <= request + 8192; limit += 8192) {
            int want = request, actual = request;
            while (want > limit && want > RCV_BUFFER_SIZE_MIN) {
                want -= RCV_BUFFER_SIZE_STEP;
                if (want < RCV_BUFFER_SIZE_MIN) want = RCV_BUFFER_SIZE_MIN;
            }
            calls = selected = 0;
            int rc = ar_set_receive_buffer(7, &actual);
            assert((rc == 0) == (want <= limit));
            if (!rc) assert(selected == want && actual == want);
            assert(calls <= 10);
            if (rc) assert(calls <= 2);
            if (request <= limit) assert(calls == 1);
        }
    }
    failure = EINVAL;
    calls = limit = 0;
    int size = 65536;
    assert(ar_set_receive_buffer(7, &size) == -1 && calls == 1);
    enabled = false;
    calls = 0;
    assert(ar_set_receive_buffer(7, &size) == -1 && calls == 4);
}
