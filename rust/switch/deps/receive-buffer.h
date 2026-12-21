// Switch BSD reserves socket buffers from a fixed pool. Try the requested
// size first, then the floor. Search only if the floor actually fits.
// A failed setsockopt leaves the last successful reservation intact.
extern bool artemis_adaptive_buffer(void);
static int ar_set_receive_buffer(SOCKET fd, int* size) {
    if (!artemis_adaptive_buffer()) {
        // Unmodified Moonlight size sequence for LAN and opted-out profiles.
        for (;;) {
            int result = setsockopt(fd, SOL_SOCKET, SO_RCVBUF, (char*)size, sizeof(*size));
            if (result == 0 || *size <= RCV_BUFFER_SIZE_MIN) return result;
            *size -= RCV_BUFFER_SIZE_STEP;
            if (*size < RCV_BUFFER_SIZE_MIN) *size = RCV_BUFFER_SIZE_MIN;
        }
    }
    const int request = *size;
    int rc = setsockopt(fd, SOL_SOCKET, SO_RCVBUF, (char*)size, sizeof(*size));
    if (rc == 0 || request <= RCV_BUFFER_SIZE_MIN || LastSocketError() != ENOBUFS)
        return rc;
    *size = RCV_BUFFER_SIZE_MIN;
    rc = setsockopt(fd, SOL_SOCKET, SO_RCVBUF, (char*)size, sizeof(*size));
    if (rc != 0) return rc;

    // Search the original descending 16 KiB steps by index.
    int failed = 0;
    int fits = 1 + (request - RCV_BUFFER_SIZE_MIN - 1) / RCV_BUFFER_SIZE_STEP;
    while (fits - failed > 1) {
        int step = failed + (fits - failed) / 2;
        int candidate = request - step * RCV_BUFFER_SIZE_STEP;
        if (setsockopt(fd, SOL_SOCKET, SO_RCVBUF, (char*)&candidate, sizeof(candidate)) == 0) {
            *size = candidate;
            fits = step;
        } else if (LastSocketError() == ENOBUFS) {
            failed = step;
        } else {
            break;
        }
    }
    return 0;
}
