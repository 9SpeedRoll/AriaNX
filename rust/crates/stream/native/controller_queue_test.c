// Run the staged implementation in a separate process. No send thread, peer
// or socket is needed. Polling one item makes queue pressure deterministic.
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

int main(void) {
    void* head = NULL;
    PPACKET_HOLDER first;
    AppVersionQuad[0] = 7;
    AppVersionQuad[3] = -1;
    begin();
    CHECK(LiSendMouseButtonEvent(BUTTON_ACTION_PRESS, BUTTON_MOUSE_LEFT) == LBQ_SUCCESS);
    CHECK(state(1, A_FLAG, 0) == LBQ_SUCCESS);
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
