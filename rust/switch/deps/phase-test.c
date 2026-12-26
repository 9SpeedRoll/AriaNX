// Host fixture for the actual Switch control extension. No socket or SDK.
#include <assert.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <threads.h>

enum { CTRL_CHANNEL_GENERIC = 0, ENET_PACKET_FLAG_RELIABLE = 1 };
static uint64_t now;
static uint64_t PltGetMillis(void) { return now; }
static uint8_t sent[16];
static unsigned count, delivery;
static bool sendMessageEnet(short type, short len, const void* payload, uint8_t channel,
                            uint32_t flags, bool batch) {
    assert(type == 0x5530 && len == 16 && channel == 0 && batch);
    count++;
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
    for (int i = 1; i <= PUBLICATIONS; ++i) ArtemisPhasePublish(30, 16666667 + i, -i, i);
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
        unsigned before = count;
        phaseFlush();
        if (before == count) continue;
        uint32_t serial = read32(sent + 12);
        assert(serial > last && serial <= PUBLICATIONS);
        assert(read32(sent + 4) == 16666667u + serial);
        assert(read32(sent + 8) == 0u - serial);
        last = serial;
    } while (!finished);
    assert(thrd_join(writer, NULL) == thrd_success);
    assert(last == PUBLICATIONS);
}

int main(void) {
    const char* offer = "v=0\r\na=x-rl-control:0x5531\r\na=x-rl-control:0x5538, 0x5530\t,0x5535\r\n";
    describe(offer, false);
    assert(!ArtemisPhaseSupported());
    describe("a=x-rl-control:0x55301,0x05530,0x5530x,121808,0x553\n"
             "aa=x-rl-control:0x5530\na=x-rl-control:0x5531", true);
    assert(!ArtemisPhaseSupported());
    ArtemisPhasePublish(20, 16666667, -1, 200);
    phaseFlush();
    assert(!count);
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
    assert(count == 1 && delivery == 0 && memcmp(sent, regular, 16) == 0);
    ArtemisPhasePublish(30, 16666667, 99, 400);
    now += 501;
    phaseFlush();
    assert(count == 1);
    ArtemisPhasePublish(30, 16666667, 100, 400);
    ArtemisPhasePublish(0, 0, 0, 0);
    phaseFlush();
    const uint8_t release[16] = {1};
    assert(count == 2 && delivery == ENET_PACKET_FLAG_RELIABLE && memcmp(sent, release, 16) == 0);

    ArtemisPhasePublish(30, 16666667, 9000, 1000);
    phaseEnd();
    describe(offer, true);
    phaseFlush();
    assert(count == 2); // Report from previous connection discarded
    phaseEnd();
    phaseBegin(true);
    assert(!ArtemisPhaseSupported());
    describe(offer, true);
    testMailbox();
    phaseEnd();
    puts("Phase negotiation, delivery, expiry, reconnect and concurrent publication passed");
    return 0;
}
