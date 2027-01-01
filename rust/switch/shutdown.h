// Final exit only. The applet thread owns this timer and all joins. A stuck
// join must never return to the loader with workers executing in NRO memory.
static Thread exit_timer;
static UEvent cleanup_done;
static bool exit_armed;

static void enforce_exit_deadline(void *unused) {
    (void)unused;
    // Leave margin before Horizon's 15-second forced exit.
    if (R_FAILED(waitSingle(waiterForUEvent(&cleanup_done), 10000000000ULL)))
        svcExitProcess();
}

void artemis_begin_shutdown(void) {
    if (exit_armed) return;
    ueventCreate(&cleanup_done, false);
    if (R_FAILED(threadCreate(&exit_timer, enforce_exit_deadline, NULL, NULL,
                              0x4000, 0x20, -2)) ||
        R_FAILED(threadStart(&exit_timer)))
        svcExitProcess();
    exit_armed = true;
}

static void finish_shutdown(void) {
    if (!exit_armed) return;
    ueventSignal(&cleanup_done);
    if (R_FAILED(waitSingle(waiterForThread(&exit_timer), 500000000ULL)) ||
        R_FAILED(threadClose(&exit_timer)))
        svcExitProcess();
    exit_armed = false;
}
