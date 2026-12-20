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

static int write_after_ms(Worker *w, unsigned ms) {
    s16 pcm[FRAMES * CHANNELS] = {42};
    ticks += ms * 1000000ULL;
    return ar_audio_write(w, pcm);
}

static void fill(Worker *w, int queued) {
    for (int i = queued; i < BUFFERS; ++i) assert(write_after_ms(w, 0) == 0);
    assert(ar_audio_queued(w) == BUFFERS * FRAMES);
}

static void stall_until_deadline(Worker *w) {
    // A burst of submissions cannot exhaust the recovery budget.
    for (int i = 0; i < 30; ++i) assert(write_after_ms(w, 0) == 2);
    for (int i = 0; i < 4; ++i) assert(write_after_ms(w, 120) == 2);
    assert(write_after_ms(w, 19) == 2);
}

static void test_full_pool_recovery(void) {
    Worker *w = ar_audio_open(FRAMES, BUFFERS);
    assert(w);
    unsigned before = stops;
    fill(w, 0);
    stall_until_deadline(w);
    // Applet suspension and an explicitly paused voice do not count.
    assert(write_after_ms(w, 5000) == 2);
    paused = true;
    for (int i = 0; i < 10; ++i) assert(write_after_ms(w, 100) == 2);
    paused = false;
    stall_until_deadline(w);
    assert(stops == before);
    // A single played sample counts as progress even with no free wave.
    advance = 1;
    assert(write_after_ms(w, 1) == 2);
    assert(ar_audio_queued(w) == BUFFERS * FRAMES - 1);
    stall_until_deadline(w);
    assert(stops == before);
    // Playback progress just before the deadline cancels the stall.
    assert(ar_audio_wait(w));
    assert(write_after_ms(w, 1) == 0);
    stall_until_deadline(w);
    assert(stops == before);
    assert(write_after_ms(w, 1) == 1);
    ++before;
    assert(stops == before);
    assert(ar_audio_queued(w) == FRAMES);
    // Real progress after a restart permits recovery from a future stall.
    fill(w, 1);
    assert(ar_audio_wait(w));
    assert(write_after_ms(w, 5) == 0);
    stall_until_deadline(w);
    assert(write_after_ms(w, 1) == 1);
    ++before;
    assert(stops == before);
    // Simply accepting new buffers does not prove the voice is draining.
    fill(w, 1);
    stall_until_deadline(w);
    assert(write_after_ms(w, 1) == -1);
    assert(stops == before);
    ar_audio_close(w);
    assert(stops == before + 1);

    w = ar_audio_open(FRAMES, BUFFERS);
    assert(w);
    fill(w, 0);
    assert(ar_audio_wait(w));
    assert(ar_audio_queued(w) == (BUFFERS - 1) * FRAMES);
    ar_audio_close(w);
}

static void test_stalled_close(void) {
    Worker *w = ar_audio_open(FRAMES, BUFFERS);
    assert(w);
    s16 pcm[FRAMES * CHANNELS] = {42};
    assert(ar_audio_write(w, pcm) == 0);
    int before = closed;
    stall_update = true;
    // The close budget expires while the driver call is stalled. The caller
    // returns instead of pinning the audio worker, the stream owner or the
    // applet loop. Nothing has been released yet.
    ar_audio_close(w);
    assert(closed == before);
    // Once the driver recovers, the next open drains the parked worker. Its
    // teardown finishes exactly once: the pool is freed and the renderer
    // exits exactly once before anything new initializes.
    release_update = true;
    Worker *next = ar_audio_open(FRAMES, BUFFERS);
    assert(next);
    stall_update = false;
    release_update = false;
    assert(closed == before + 1);
    // The reopened worker is fully usable and closes normally.
    assert(ar_audio_write(next, pcm) == 0);
    assert(ar_audio_wait(next));
    ar_audio_close(next);
    assert(closed == before + 2);
}

static void test_stalled_request(bool during_open) {
    int before = closed;
    stall_update = during_open;
    Worker *w = ar_audio_open(FRAMES, BUFFERS);
    if (during_open) {
        assert(!w);
    } else {
        assert(w);
        s16 pcm[FRAMES * CHANNELS] = {42};
        stall_update = true;
        assert(ar_audio_write(w, pcm) == -1);
        pcm[0] = 99;
        assert(ar_audio_write(w, pcm) == -1);
        assert(w->pcm[0] == 42);
        assert(!ar_audio_wait(w));
        assert(!ar_audio_clear(w));
        assert(ar_audio_queued(w) == -1);
        ar_audio_close(w);
    }
    assert(parked && closed == before);
    release_update = true;
    Worker *next = ar_audio_open(FRAMES, BUFFERS);
    assert(next && !parked && closed == before + 1);
    stall_update = false;
    release_update = false;
    ar_audio_close(next);
    assert(closed == before + 2);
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
    sink_id = -1;
    assert(!ar_audio_open(FRAMES, BUFFERS));
    sink_id = 0;
    start_result = 1;
    assert(!ar_audio_open(FRAMES, BUFFERS));
    start_result = 0;
    assert(closed == 24);
    test_full_pool_recovery();
    test_stalled_close();
    test_stalled_request(false);
    test_stalled_request(true);
}
