// Exercise the pinned ENet sender and timeout path. The socket stub implements
// the native queue's nonblocking contract, including zero on packet 65.
#include <assert.h>
#include <string.h>
#include <enet/enet.h>
static int queued, attempts, released, flagged;
static unsigned char last;
static int pipe_send(ENetSocket fd, const ENetAddress *dst, const ENetAddress *src,
                     const ENetBuffer *buffers, size_t count) {
    int n = 0;
    ++attempts;
    if (queued == 64) return 0;
    ++queued;
    for (size_t i = 0; i < count; ++i) n += (int)buffers[i].dataLength;
    last = *(unsigned char *)buffers[count - 1].data;
    return n;
}
#define enet_socket_send pipe_send
#include "protocol.c"

static void ENET_CALLBACK released_packet(ENetPacket *packet) {
    ++released;
    if (packet->flags & ENET_PACKET_FLAG_SENT) ++flagged;
}

static void submit(ENetPeer *peer, unsigned char byte, int reliable) {
    ENetPacket *packet = enet_packet_create(&byte, 1, reliable ? ENET_PACKET_FLAG_RELIABLE : 0);
    assert(packet);
    packet->freeCallback = released_packet;
    assert(enet_peer_send(peer, 0, packet) == 0);
    assert(enet_protocol_send_outgoing_commands(peer->host, NULL, 0) == 0);
}

int main(void) {
    assert(enet_initialize() == 0);
    ENetHost *host = enet_host_create(AF_INET, NULL, 1, 1, 0, 0);
    assert(host);
    ENetPeer *peer = host->peers;
    peer->channels = enet_malloc(sizeof(ENetChannel));
    memset(peer->channels, 0, sizeof(ENetChannel));
    peer->channelCount = 1;
    enet_list_clear(&peer->channels->incomingReliableCommands);
    enet_list_clear(&peer->channels->incomingUnreliableCommands);
    enet_peer_on_connect(peer);
    peer->state = ENET_PEER_STATE_CONNECTED;
    peer->outgoingPeerID = 0;
    host->serviceTime = peer->lastReceiveTime = 1;
    for (int i = 0; i < 64; ++i) submit(peer, (unsigned char)i, 0);
    assert(host->totalSentPackets == 64 && queued == 64 && flagged == 64);
    enet_uint32 bytes = host->totalSentData;
    submit(peer, 65, 0);
    assert(released == 65 && flagged == 64 && attempts == 65);
    assert(host->totalSentPackets == 64 && host->totalSentData == bytes);
    assert(enet_list_empty(&peer->outgoingCommands));
    submit(peer, 66, 1);
    assert(attempts == 66 && released == 65 && last == 63);
    assert(host->totalSentPackets == 64 && host->totalSentData == bytes);
    assert(!enet_list_empty(&peer->sentReliableCommands));
    queued = 0;
    host->serviceTime = peer->nextTimeout;
    peer->lastReceiveTime = host->serviceTime;
    assert(enet_protocol_send_outgoing_commands(host, NULL, 1) == 0);
    assert(attempts == 67 && queued == 1 && last == 66);
    assert(host->totalSentPackets == 65 && host->totalSentData > bytes);
    assert(released == 65); // no fabricated acknowledgement
    submit(peer, 67, 0);
    assert(queued == 2 && last == 67 && released == 66 && flagged == 65);
    enet_host_destroy(host);
    enet_deinitialize();
    return 0;
}
