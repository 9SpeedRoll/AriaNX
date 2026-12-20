// Compile as C11 with tests/audren on the include path, never for Switch.
#include "../../native/audren.c"

static void threadClose(Thread *thread) {
    // The desktop test primitives require explicit destruction.
    Worker *w = thread->arg;
    mtx_destroy(&w->mutex);
    cnd_destroy(&w->changed);
}

static int submit_and_close(void *arg) {
    Worker *worker = arg;
    s16 pcm[FRAMES * CHANNELS] = {42};
    assert(!thrd_equal(owner, thrd_current()));
    assert(ar_audio_write(worker, pcm) == 0); // initial fill
    assert(ar_audio_queued(worker) == FRAMES);
    assert(ar_audio_wait(worker));
    assert(ar_audio_queued(worker) == 0);
    assert(ar_audio_write(worker, pcm) == 1); // drained
    assert(ar_audio_write(worker, pcm) == 0); // still playing
    assert(ar_audio_clear(worker));
    assert(ar_audio_write(worker, pcm) == 0); // first fill after reset
    ar_audio_close(worker);
    return 0;
}

int main(void) {
    fail_init = true;
    assert(!ar_audio_open(FRAMES, BUFFERS));
    fail_init = false;
    // The first update happens after service, driver, voice and DMA setup.
    fail_update = true;
    assert(!ar_audio_open(FRAMES, BUFFERS));
    assert(closed == 1);
    fail_update = false;

    // A missed event must leave the active wave intact. A broken event
    // reports failure, after which close still joins and permits reopen.
    Worker *stalled = ar_audio_open(FRAMES, BUFFERS);
    s16 pcm[FRAMES * CHANNELS] = {42};
    assert(stalled);
    assert(ar_audio_write(stalled, pcm) == 0);
    wait_result = KERNELRESULT(TimedOut);
    assert(ar_audio_wait(stalled));
    assert(ar_audio_queued(stalled) == FRAMES);
    wait_result = KERNELRESULT(InvalidHandle);
    assert(!ar_audio_wait(stalled));
    ar_audio_close(stalled);
    assert(closed == 2);
    wait_result = 0;
    for (int i = 0; i < 20; ++i) {
        Worker *worker = ar_audio_open(FRAMES, BUFFERS);
        assert(worker && !thrd_equal(owner, thrd_current()));
        thrd_t caller;
        assert(thrd_create(&caller, submit_and_close, worker) == thrd_success);
        assert(thrd_join(caller, NULL) == thrd_success);
        assert(closed == i + 3);
    }
}
