// Host fixture for the actual Switch control extension. No socket or SDK.
#include <assert.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <threads.h>

enum { CTRL_CHANNEL_GENERIC = 0, ENET_PACKET_FLAG_RELIABLE = 1 };
static uint64_t clockMs;
static uint64_t PltGetMillis(void) { return clockMs; }
static uint8_t sent[16];
static unsigned phaseCount, delivery;
static unsigned requests, reports;
static bool rejectRequest;
static uint8_t fecBytes[24];
static bool sendMessageEnet(short type, short len, const void* payload, uint8_t channel,
                            uint32_t flags, bool batch) {
    assert(channel == 0 && batch);
    if (type == 0x5536) {
        const uint8_t expected[] = {1, 1, 0, 0};
        assert(flags == ENET_PACKET_FLAG_RELIABLE && len == 4 && !memcmp(payload, expected, 4));
        if (rejectRequest) return false;
        requests++;
        return true;
    }
    if (type == 0x5539) {
        assert(!flags && len == 24);
        memcpy(fecBytes, payload, sizeof(fecBytes));
        reports++;
        return true;
    }
    assert(type == 0x5530 && len == 16);
    phaseCount++;
    delivery = flags;
    memcpy(sent, payload, sizeof(sent));
    return false; // A failed report never interrupts the stream.
}

#include "phase.h"

static void describe(const char* value, bool encrypted) {
    ArtemisPhaseDescribe(value, (int)strlen(value));
    phaseBegin(encrypted);
}

static _Atomic bool done;
enum { PUBLICATIONS = 150000 };

static int publishMany(void* unused) {
    (void)unused;
    for (int i = 1; i <= PUBLICATIONS; ++i) {
        ArtemisPhasePublish(30, 16666667 + i, -i, i);
        ArtemisFecBlock((unsigned)i, 0, 0, 20, 4, 20, 1, true);
    }
    atomic_store(&done, true);
    return 0;
}

static uint32_t read32(const uint8_t* bytes) {
    return bytes[0] | (uint32_t)bytes[1] << 8 | (uint32_t)bytes[2] << 16 | (uint32_t)bytes[3] << 24;
}

// Race producer and consumer. Skipping reports is fine, mixing fields or
// sending an older report after a newer one is not.
static void testMailbox(void) {
    thrd_t writer;
    assert(thrd_create(&writer, publishMany, NULL) == thrd_success);
    uint32_t last = 0;
    bool finished;
    do {
        finished = atomic_load(&done);
        unsigned before = phaseCount;
        phaseFlush();
        FecTotals snapshot = fec.slots[fec.reader];
        assert(snapshot.data == snapshot.missing * 20 && snapshot.parity == snapshot.missing);
        if (before == phaseCount) continue;
        uint32_t serial = read32(sent + 12);
        assert(serial > last && serial <= PUBLICATIONS);
        assert(read32(sent + 4) == 16666667u + serial);
        assert(read32(sent + 8) == 0u - serial);
        last = serial;
    } while (!finished);
    assert(thrd_join(writer, NULL) == thrd_success);
    assert(last == PUBLICATIONS);
    assert(fec.slots[fec.reader].missing == PUBLICATIONS);
}

static void testRubylight(void) {
    const char* all = "a=x-rl-control:0x5530, 0X5536\r\na=x-rl-control:21817\r\n";
    for (unsigned i = 0; i < 8; ++i) {
        bool video = (i & 1) != 0, wifi = (i & 2) != 0, automatic = (i & 4) != 0;
        ArtemisRubylightSetup(video, wifi, automatic);
        ArtemisPhaseDescribe(all, (int)strlen(all));
        assert(ArtemisClientWireless() == (video && wifi));
        phaseBegin(true);
        assert(ArtemisPhaseSupported() == video);
        assert(ArtemisHostTimingEnabled() == video);
        assert(fec.enabled == (video && automatic));
        phaseEnd();
    }
    // The paused client passes no video capability even when the host
    // offers every extension. Neither the launch nor later pings opt in.
    ArtemisRubylightSetup(false, false, false);
    describe(all, true);
    assert(!ArtemisClientWireless() && !ArtemisPhaseSupported());
    assert(!ArtemisHostTimingEnabled() && !fec.enabled);
    ArtemisFecBlock(1, 0, 0, 20, 4, 20, 0, true);
    phaseFlush();
    clockMs += 1000;
    phaseFlush();
    assert(!requests && !reports && !phaseCount);
    phaseEnd();
    ArtemisRubylightSetup(true, true, true);
    describe(all, false);
    phaseFlush();
    assert(!requests && !fec.enabled && !ArtemisPhaseSupported());
    const char* stock = "a=x-ml-general.featureFlags:3\na=x-rl-control:0x55360,218170,0x05539";
    ArtemisPhaseDescribe(stock, (int)strlen(stock));
    assert(!ArtemisClientWireless());
    phaseBegin(true);
    phaseFlush();
    assert(!requests && !fec.enabled);
    describe("a=x-rl-control:21814, 0x5539", true);
    assert(!ArtemisPhaseSupported());
    rejectRequest = true;
    phaseFlush();
    assert(!timingRequested && !requests);
    rejectRequest = false;
    phaseFlush();
    phaseFlush();
    assert(requests == 1 && reports == 0);

    // Two extended entries, including frame-number wrap. One stale slot
    // collision must not substitute timing for a different picture.
    uint8_t timing[76] = {1, 2, 16, 0};
    phasePut32(timing + 4, UINT32_MAX);
    phasePut32(timing + 8, 4200);
    phasePut32(timing + 12, 200);
    phasePut32(timing + 16, 1700);
    phasePut32(timing + 20, 2100);
    phasePut32(timing + 28, 3800);
    phasePut32(timing + 40, 3900);
    timingReceive(timing, sizeof(timing));
    assert(!ArtemisHostPreSendUs(UINT32_MAX)); // malformed second entry rejects report
    phasePut32(timing + 40, 3000);
    timingReceive(timing, 43);
    assert(!ArtemisHostPreSendUs(0));
    timingReceive(timing, sizeof(timing));
    assert(ArtemisHostPreSendUs(UINT32_MAX) == 2100 && ArtemisHostPreSendUs(0) == 800);
    assert(!ArtemisHostPreSendUs(HOST_TIMING_SLOTS));
    timing[1] = 1;
    timing[2] = 0;
    for (unsigned frame = 1; frame < 600; ++frame) {
        phasePut32(timing + 4, frame);
        timingReceive(timing, 24);
    }
    assert(ArtemisHostPreSendUs(0) == 800 && ArtemisHostPreSendUs(599) == 2100);
    phasePut32(timing + 4, HOST_TIMING_SLOTS);
    timingReceive(timing, 24);
    assert(ArtemisHostPreSendUs(HOST_TIMING_SLOTS) == 2100 && !ArtemisHostPreSendUs(0));

    // No synthetic parity loss on clean blocks. A repaired hole, a frame
    // skipped by the host and a locally abandoned tail all count differently.
    clockMs = 300;
    ArtemisFecBlock(1, 0, 0, 20, 4, 20, 0, true);
    ArtemisFecBlock(3, 0, 0, 20, 4, 20, 1, true);
    clockMs += 999;
    phaseFlush();
    assert(!reports);
    clockMs++;
    phaseFlush();
    assert(reports == 1 && read32(fecBytes) == 1 && !read32(fecBytes + 4));
    assert(read32(fecBytes + 8) == 40 && read32(fecBytes + 12) == 1);
    assert(read32(fecBytes + 16) == 1 && read32(fecBytes + 20) == (1000u << 16));
    ArtemisFecBlock(4, 0, 2, 20, 4, 16, 2, false);
    ArtemisFecBlock(5, 0, 0, 20, 4, 20, 0, true);
    clockMs += 249;
    phaseFlush();
    assert(reports == 1);
    clockMs++;
    phaseFlush();
    assert(reports == 2 && read32(fecBytes + 4) == 1 && read32(fecBytes + 8) == 40);
    assert(read32(fecBytes + 12) == 4 && read32(fecBytes + 16) == 8);
    assert(read32(fecBytes + 20) == ((250u << 16) | 1));
    ArtemisFecBlock(6, 0, 1, 20, 4, 20, 0, true);
    ArtemisFecBlock(7, 0, 0, 20, 4, 20, 0, true);
    clockMs += 300;
    phaseFlush();
    assert(reports == 3 && read32(fecBytes + 8) == 60 && read32(fecBytes + 16) == 24);
    clockMs += 5001;
    phaseFlush();
    assert(reports == 3);
    clockMs += 1000;
    phaseFlush();
    assert(reports == 4 && read32(fecBytes + 4) == 3 && !read32(fecBytes + 8));
    phaseEnd();
    assert(!ArtemisHostTimingEnabled());
    describe(all, true);
    clockMs += 1000;
    phaseFlush();
    assert(requests == 2 && reports == 4 && !ArtemisHostPreSendUs(HOST_TIMING_SLOTS));
    phaseEnd();
}

#ifdef TEST_RTP_QUEUE
void rejectQueueGap(uint32_t frame, unsigned expected, unsigned block, unsigned last, uint32_t info);
#else
#define rejectQueueGap ArtemisFecGap
#endif

static void testQueueGaps(void) {
    const uint32_t info = (20u << 22) | (20u << 4);
    fecBegin(true);
    ArtemisFecBlock(1, 0, 0, 20, 4, 20, 0, true);
    // Block 1 arrives first. The queue drops it and advances to frame 3.
    rejectQueueGap(2, 0, 1, 1, info);
    ArtemisFecBlock(3, 0, 0, 20, 4, 20, 0, true);
    clockMs += 250;
    fecFlush();
    assert(read32(fecBytes + 8) == 60 && read32(fecBytes + 12) == 4);
    assert(read32(fecBytes + 16) == 24 && read32(fecBytes + 20) == ((250u << 16) | 1));
    // After block 0, only blocks 1 and 2 are missing. Never charge block 3.
    ArtemisFecBlock(4, 0, 3, 20, 4, 20, 0, true);
    rejectQueueGap(4, 1, 3, 3, info);
    ArtemisFecBlock(5, 0, 0, 20, 4, 20, 0, true);
    clockMs += 250;
    fecFlush();
    assert(read32(fecBytes + 8) == 80 && read32(fecBytes + 12) == 8);
    assert(read32(fecBytes + 16) == 48 && read32(fecBytes + 20) == ((250u << 16) | 2));
    fecBegin(false);
}

int main(void) {
    testRubylight();
    testQueueGaps();
    const char* offer = "v=0\r\na=x-rl-control:0x5531\r\na=x-rl-control:0x5538, 0x5530\t,0x5535\r\n";
    describe(offer, false);
    assert(!ArtemisPhaseSupported());
    describe("a=x-rl-control:0x55301,0x05530,0x5530x,121808,0x553\n"
             "aa=x-rl-control:0x5530\na=x-rl-control:0x5531", true);
    assert(!ArtemisPhaseSupported());
    ArtemisPhasePublish(20, 16666667, -1, 200);
    phaseFlush();
    assert(!phaseCount);
    describe("a=x-rl-control:21808", true);
    assert(ArtemisPhaseSupported());
    phaseEnd();
    assert(!ArtemisPhaseSupported());
    describe("a=x-rl-control:0X5530", true);
    assert(ArtemisPhaseSupported());
    phaseEnd();
    ArtemisPhaseDescribe("a=x-rl-control:0x5530", 20); // Truncated SDP
    phaseBegin(true);
    assert(!ArtemisPhaseSupported());

    describe(offer, true);
    assert(ArtemisPhaseSupported());
    ArtemisPhasePublish(29, 16666667, 0, 200);
    ArtemisPhasePublish(30, 16666667, -2, 258);
    phaseFlush();
    phaseFlush();
    const uint8_t regular[] = {1,0,30,0, 0x2b,0x50,0xfe,0, 0xfe,0xff,0xff,0xff, 2,1,0,0};
    assert(phaseCount == 1 && delivery == 0 && memcmp(sent, regular, 16) == 0);
    ArtemisPhasePublish(30, 16666667, 99, 400);
    clockMs += 501;
    phaseFlush();
    assert(phaseCount == 1);
    ArtemisPhasePublish(30, 16666667, 100, 400);
    ArtemisPhasePublish(0, 0, 0, 0);
    phaseFlush();
    const uint8_t release[16] = {1};
    assert(phaseCount == 2 && delivery == ENET_PACKET_FLAG_RELIABLE && memcmp(sent, release, 16) == 0);

    ArtemisPhasePublish(30, 16666667, 9000, 1000);
    phaseEnd();
    describe(offer, true);
    phaseFlush();
    assert(phaseCount == 2); // Report from previous connection discarded
    phaseEnd();
    phaseBegin(true);
    assert(!ArtemisPhaseSupported());
    describe("a=x-rl-control:0x5539,0x5530", true);
    testMailbox();
    phaseEnd();
    puts("Rubylight Wi-Fi, FEC, timing, phase, reconnect and concurrent publication passed");
    return 0;
}
