// Run the staged implementation synchronously without a peer or socket.
// Substitute the control transport and clock only in this translation unit.
#define sendInputPacketOnControlStream fixtureSend
#define flushInputOnControlStream fixtureFlush
#define isControlDataInTransit fixturePending
#define PltGetMillis fixtureMillis
#define PltSleepMs fixtureSleep
#include "ArtemisInputStream.c"

#define CHECK(condition) do { if (!(condition)) { \
    fprintf(stderr, "controller_queue_test failed at %d: %s\n", __LINE__, #condition); \
    return 1; \
} } while (0)

static void begin(void) {
    initializeInputStream();
    packetQueue.sizeBound = 2;
    initialized = true;
}

static void end(void) {
    initialized = false;
    LbqSignalQueueShutdown(&packetQueue);
    LbqSignalQueueShutdown(&packetHolderFreeList);
    destroyInputStream();
}

static int state(int mask, int buttons, int axis) {
    return LiSendMultiControllerEvent(0, (short)mask, buttons, 0, 0, (short)axis, 0, 0, 0);
}

static int arrival(void) {
    return LiSendControllerArrivalEvent(0, 1, 0, A_FLAG, 0);
}

enum stop_at { BEFORE_TEXT, WAIT_ACK, SETTLING, BETWEEN_POINTS, AFTER_TEXT };
static enum stop_at stopAt;
static uint64_t elapsed;
static int flushes, releases, points;
static bool unexpected;

uint64_t fixtureMillis(void) { return elapsed; }
void fixtureFlush(void) { flushes++; }
bool fixturePending(void) { return stopAt == WAIT_ACK; }

void fixtureSleep(int ms) {
    elapsed += ms;
    if (stopAt == WAIT_ACK || stopAt == SETTLING) {
        LbqSignalQueueDrain(&packetQueue);
    }
}

int fixtureSend(unsigned char* data, int length, uint8_t channel, uint32_t flags, bool more) {
    uint32_t magic = ((PNV_INPUT_HEADER)data)->magic;
    if (magic == LE32(KEY_UP_EVENT_MAGIC)) {
        releases++;
        LbqSignalQueueDrain(&packetQueue);
    }
    else if (magic == LE32(UTF8_TEXT_EVENT_MAGIC)) {
        const char* text = ((PNV_UNICODE_PACKET)data)->text;
        if (releases || elapsed < 50 || (points == 0
            ? (length != sizeof(NV_INPUT_HEADER) + 2 || memcmp(text, "\xc3\xa9", 2))
            : (length != sizeof(NV_INPUT_HEADER) + 1 || *text != 'x'))) {
            unexpected = true;
        }
        points++;
        if (stopAt == BETWEEN_POINTS) {
            LbqSignalQueueDrain(&packetQueue);
        }
    }
    else {
        unexpected = true;
    }
    return 0;
}

static int unicodeDrain(enum stop_at when, int expectedPoints, uint64_t expectedDelay) {
    begin();
    encryptedControlStream = true;
    stopAt = when;
    elapsed = flushes = releases = points = 0;
    unexpected = false;
    CHECK(LiSendUtf8TextEvent("\xc3\xa9x", 3) == LBQ_SUCCESS);
    CHECK(LiSendKeyboardEvent(65, KEY_ACTION_UP, 0) == LBQ_SUCCESS);
    if (when == BEFORE_TEXT) {
        LbqSignalQueueDrain(&packetQueue);
    }
    inputSendThreadProc(NULL);
    CHECK(!unexpected && flushes == (when != BEFORE_TEXT));
    CHECK(elapsed == expectedDelay && points == expectedPoints);
    CHECK(releases == 1 && packetQueue.currentSize == 0);
    end();
    return 0;
}

int main(void) {
    void* head = NULL;
    PPACKET_HOLDER first;
    AppVersionQuad[0] = 7;
    AppVersionQuad[3] = -1;
    CHECK(unicodeDrain(BEFORE_TEXT, 0, 0) == 0);
    CHECK(unicodeDrain(WAIT_ACK, 0, 5) == 0);
    CHECK(unicodeDrain(SETTLING, 0, 5) == 0);
    CHECK(unicodeDrain(BETWEEN_POINTS, 1, 50) == 0);
    CHECK(unicodeDrain(AFTER_TEXT, 2, 50) == 0);
    // Switch ZL/ZR travel as trigger values, even for digital presses.
    // Leave the sender asleep across a complete tap on each side.
    for (int side = 0; side < 2; side++) {
        begin();
        CHECK(LiSendMultiControllerEvent(0, 1, 0, side ? 0 : 255, side ? 255 : 0,
                                         0, 0, 0, 0) == LBQ_SUCCESS);
        first = currentQueuedControllerPacket[0];
        CHECK(state(1, 0, 0) == LBQ_SUCCESS);
        CHECK(packetQueue.currentSize == 2);
        CHECK(first->packet.multiController.leftTrigger == (side ? 0 : 255));
        CHECK(first->packet.multiController.rightTrigger == (side ? 255 : 0));
        CHECK(currentQueuedControllerPacket[0]->packet.multiController.leftTrigger == 0);
        CHECK(currentQueuedControllerPacket[0]->packet.multiController.rightTrigger == 0);
        end();
    }
    begin();
    packetQueue.sizeBound = 4;
    CHECK(state(1, 0, 0) == LBQ_SUCCESS);
    CHECK(state(1, 0, 16000) == LBQ_SUCCESS);
    CHECK(state(1, 0, -16000) == LBQ_SUCCESS);
    CHECK(state(1, 0, 0) == LBQ_SUCCESS);
    CHECK(packetQueue.currentSize == 4);
    end();
    begin();
    CHECK(LiSendMouseButtonEvent(BUTTON_ACTION_PRESS, BUTTON_MOUSE_LEFT) == LBQ_SUCCESS);
    CHECK(state(1, A_FLAG, 1) == LBQ_SUCCESS);
    first = currentQueuedControllerPacket[0];
    CHECK(first && packetQueue.currentSize == 2);
    CHECK(state(1, A_FLAG, 2) == LBQ_SUCCESS); // axes can still batch
    CHECK(first->packet.multiController.leftStickX == LE16(2));
    CHECK(state(1, 0, 0) == LBQ_BOUND_EXCEEDED);
    CHECK(currentQueuedControllerPacket[0] == first);
    CHECK(state(1, 0, 0) == LBQ_BOUND_EXCEEDED);
    CHECK(LbqPollQueueElement(&packetQueue, &head) == LBQ_SUCCESS);
    freePacketHolder(head);
    CHECK(state(1, 0, 0) == LBQ_SUCCESS);
    CHECK(packetQueue.currentSize == 2 && packetQueue.head->data == first);
    CHECK(first->packet.multiController.buttonFlags == LE16(A_FLAG));
    CHECK(packetQueue.tail->data == currentQueuedControllerPacket[0]);
    CHECK(currentQueuedControllerPacket[0]->packet.multiController.buttonFlags == 0);
    end(); // simulate terminal failure with unconsumed packets

    begin();
    CHECK(!currentQueuedControllerPacket[0]);
    CHECK(state(1, 0, 0) == LBQ_SUCCESS);
    CHECK(state(0, 0, 0) == LBQ_SUCCESS);
    CHECK(packetQueue.currentSize == 2);
    end();

    begin();
    CHECK(state(1, 0, 0) == LBQ_SUCCESS);
    CHECK(arrival() == LBQ_BOUND_EXCEEDED);
    CHECK(packetQueue.currentSize == 1); // metadata must not have escaped
    CHECK(LbqPollQueueElement(&packetQueue, &head) == LBQ_SUCCESS);
    currentQueuedControllerPacket[0] = NULL;
    freePacketHolder(head);
    CHECK(arrival() == LBQ_SUCCESS);
    CHECK(packetQueue.currentSize == 2);
    first = packetQueue.head->data;
    CHECK(first->packet.header.magic == LE32(SS_CONTROLLER_ARRIVAL_MAGIC));
    CHECK(packetQueue.tail->data == currentQueuedControllerPacket[0]);
    CHECK(currentQueuedControllerPacket[0]->packet.header.magic == LE32(MULTI_CONTROLLER_MAGIC_GEN5));
    end();

    begin();
    packetQueue.sizeBound = 3;
    CHECK(state(1, 0, 0) == LBQ_SUCCESS);
    CHECK(arrival() == LBQ_SUCCESS);
    CHECK(packetQueue.currentSize == 3); // fallback cannot update the older batch
    end();

    AppVersionQuad[3] = 0;
    begin();
    CHECK(state(0, 0, 0) == LBQ_SUCCESS);
    CHECK(arrival() == LBQ_SUCCESS); // legacy host needs only one slot
    CHECK(packetQueue.currentSize == 2);
    end();
    return 0;
}
