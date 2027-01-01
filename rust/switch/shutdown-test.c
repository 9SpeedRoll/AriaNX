// Deterministic libnx substitutes. No real waits or process exits.
#include <assert.h>
#include <stdbool.h>
#include <stddef.h>
#include <setjmp.h>
typedef int Thread;
typedef bool UEvent;
#define R_FAILED(rc) ((rc) != 0)
static jmp_buf terminated;
static unsigned starts, closes;
static bool fail_start, stuck;
static void (*timer)(void *);
static void svcExitProcess(void) { longjmp(terminated, 1); }
static void ueventCreate(UEvent *e, bool clear) { assert(!clear); *e = false; }
static void ueventSignal(UEvent *e) { *e = true; }
static int threadCreate(Thread *t, void (*fn)(void *), void *arg, void *stack,
                        int size, int priority, int cpu) {
    assert(t && !arg && !stack && size > 0 && priority > 0 && cpu == -2);
    timer = fn;
    return 0;
}
static int threadStart(Thread *t) { assert(t); ++starts; return fail_start; }
static int threadClose(Thread *t) { assert(t); ++closes; return 0; }
#define waiterForThread(t) 1
#define waiterForUEvent(e) 0
static int waitSingle(int thread, unsigned long long timeout);
#include "shutdown.h"
static int waitSingle(int thread, unsigned long long timeout) {
    if (!thread) {
        assert(timeout == 10000000000ULL);
        return !cleanup_done;
    }
    assert(timeout == 500000000ULL && cleanup_done);
    if (stuck) return 1;
    timer(NULL);
    return 0;
}
int main(void) {
    finish_shutdown();
    artemis_begin_shutdown();
    artemis_begin_shutdown();
    assert(starts == 1 && !cleanup_done);
    finish_shutdown();
    finish_shutdown();
    assert(closes == 1 && !exit_armed);
    fail_start = true;
    if (!setjmp(terminated)) { artemis_begin_shutdown(); assert(0); }
    fail_start = false;
    artemis_begin_shutdown();
    if (!setjmp(terminated)) { timer(NULL); assert(0); }
    assert(closes == 1 && !cleanup_done);
    stuck = true;
    if (!setjmp(terminated)) { finish_shutdown(); assert(0); }
    assert(closes == 1 && exit_armed);
    return 0;
}
