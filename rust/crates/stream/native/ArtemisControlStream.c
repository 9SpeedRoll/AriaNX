// The pinned ControlStream.c, plus one query that needs its private peer.
#include "ControlStream.c"

// Milliseconds since the host last acknowledged anything, or 0 without a link.
// Pings go out every 100 ms, so a healthy link stays well under a second.
uint32_t ArtemisControlSilenceMs(void) {
    uint32_t silence = 0;
    PltLockMutex(&enetMutex);
    if (peer != NULL && peer->state == ENET_PEER_STATE_CONNECTED && peer->lastReceiveTime != 0) {
        silence = ENET_TIME_DIFFERENCE(enet_time_get(), peer->lastReceiveTime);
    }
    PltUnlockMutex(&enetMutex);
    return silence;
}
