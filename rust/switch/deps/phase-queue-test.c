// Link with phase-test.c and the staged Switch common-c sources. Exercise
// RtpvAddPacket itself, with transport, decoder and recovery calls stubbed.
#include <assert.h>
#include "RtpVideoQueue.c"

int AppVersionQuad[4] = {7, 1, 431};
STREAM_CONFIGURATION StreamConfig;
CONNECTION_LISTENER_CALLBACKS ListenerCallbacks;
uint64_t PltGetMicroseconds(void) { return 0; }
void connectionSawFrame(uint32_t frame) { assert(false); }
void connectionSendFrameFecStatus(PSS_FRAME_FEC_STATUS status) {}
void queueRtpPacket(PRTPV_QUEUE_ENTRY entry) { assert(false); }
void notifyFrameLost(unsigned frame, bool speculative) { assert(!speculative); }
void reed_solomon_init(void) {}
reed_solomon* reed_solomon_new(int data, int parity) { assert(false); return NULL; }
void reed_solomon_release(reed_solomon* rs) { assert(false); }
int reed_solomon_decode(reed_solomon* rs, uint8_t** packets, uint8_t* marks, int n, int size) {
    assert(false);
    return -1;
}

void rejectQueueGap(uint32_t frame, unsigned expected, unsigned block, unsigned last, uint32_t info) {
    RTP_VIDEO_QUEUE queue;
    RtpvInitializeQueue(&queue);
    queue.currentFrameNumber = frame;
    queue.multiFecCurrentBlockNumber = (uint8_t)expected;
    uint8_t bytes[sizeof(RTP_PACKET) + 4 + sizeof(NV_VIDEO_PACKET)] = {0};
    PRTP_PACKET packet = (PRTP_PACKET)bytes;
    packet->header = FLAG_EXTENSION;
    PNV_VIDEO_PACKET video = (PNV_VIDEO_PACKET)(bytes + sizeof(RTP_PACKET) + 4);
    video->frameIndex = LE32(frame);
    video->multiFecBlocks = (uint8_t)((last << 6) | (block << 4));
    video->fecInfo = LE32(info);
    RTPV_QUEUE_ENTRY entry;
    assert(RtpvAddPacket(&queue, packet, sizeof(bytes), &entry) == RTPF_RET_REJECTED);
    assert(queue.currentFrameNumber == frame + 1);
    // Late packets for the rejected frame must not charge the same gap twice.
    assert(RtpvAddPacket(&queue, packet, sizeof(bytes), &entry) == RTPF_RET_REJECTED);
    RtpvCleanupQueue(&queue);
}
