// Model a stuck usb:ds transaction without requiring hardware.
#include <assert.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>

typedef uint64_t u64;
typedef unsigned Thread;
static unsigned stop, signals, closes;
static bool exited;
static u64 waited;
#define R_FAILED(rc) ((rc) != 0)
#define waiterForThread(t) (*(t))
static unsigned waitSingle(Thread t, u64 timeout) {
    assert(t == 42);
    waited = timeout;
    return exited ? 0 : 1;
}
static void ueventSignal(unsigned *event) {
    assert(event == &stop);
    ++signals;
}
static unsigned threadClose(Thread *t) {
    assert(exited && *t == 42);
    ++closes;
    return 0;
}
#include "worker.inc"

void test_worker(void) {
    assert(artemis_usb_finish() && !signals);
    thread = 42;
    running = true;
    artemis_usb_stop();
    assert(waited == 0 && running && !closes && signals == 1);
    assert(!reap_usb_worker(0));
    assert(!artemis_usb_finish() && waited == 500000000 && running && !closes);
    exited = true;
    assert(reap_usb_worker(0) && !running && closes == 1);
    assert(artemis_usb_finish() && closes == 1);
    puts("USB worker cancellation, delayed exit and reuse guard passed");
}
