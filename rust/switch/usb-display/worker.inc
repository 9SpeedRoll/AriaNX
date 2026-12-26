// Main thread only. Never unload the NRO or reuse DMA buffers while a
// service call or cancellation can still be executing on the old worker.
static Thread thread;
static bool running;

static bool reap_usb_worker(u64 timeout_ns) {
    if (!running) return true;
    if (R_FAILED(waitSingle(waiterForThread(&thread), timeout_ns))) return false;
    if (R_FAILED(threadClose(&thread))) return false;
    running = false;
    return true;
}

void artemis_usb_stop(void) {
    if (!running) return;
    ueventSignal(&stop);
    // The page must not block on usb:ds. Leave the thread and its static
    // storage intact if it is still servicing an IPC request.
    reap_usb_worker(0);
}

bool artemis_usb_finish(void) {
    artemis_usb_stop();
    return reap_usb_worker(500000000ULL);
}
