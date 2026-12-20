// One Windows loopback ENet peer per session. Discard all input packets.
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <enet/enet.h>

int main(int argc, char **argv) {
    if (enet_initialize() != 0) return 1;
    ENetAddress addr = {0};
    struct sockaddr_in *v4 = (struct sockaddr_in*)&addr.address;
    addr.addressLength = sizeof(*v4);
    v4->sin_family = AF_INET;
    v4->sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    ENetHost *host = enet_host_create(AF_INET, &addr, 1, 0, 0, 0);
    if (!host) return 2;
    setvbuf(stdout, NULL, _IONBF, 0);
    // The smoke test also uses an actual ENet client.
    if (argc == 2) {
        enet_address_set_port(&addr, (enet_uint16)atoi(argv[1]));
        if (!enet_host_connect(host, &addr, 3, 0)) return 3;
    } else {
        printf("PORT %u\n", ntohs(((struct sockaddr_in*)&host->address.address)->sin_port));
    }
    ENetPeer *peer = NULL;
    HANDLE input = GetStdHandle(STD_INPUT_HANDLE);
    for (;;) {
        DWORD n = 0;
        if (!PeekNamedPipe(input, NULL, 0, NULL, &n, NULL)) break;
        if (n && peer) {
            char c;
            if (!ReadFile(input, &c, 1, &n, NULL)) break;
            if (c == 'D') {
                enet_peer_disconnect(peer, 0);
                enet_host_flush(host);
            }
        }
        ENetEvent ev;
        int rc = enet_host_service(host, &ev, 10);
        if (rc < 0) return 4;
        if (!rc) continue;
        if (ev.type == ENET_EVENT_TYPE_CONNECT) {
            peer = ev.peer;
            puts("CONNECTED");
        } else if (ev.type == ENET_EVENT_TYPE_RECEIVE) {
            enet_packet_destroy(ev.packet);
        } else if (ev.type == ENET_EVENT_TYPE_DISCONNECT) {
            puts("DISCONNECTED");
            break;
        }
    }
    enet_host_destroy(host);
    enet_deinitialize();
    return 0;
}
