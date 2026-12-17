"""Run the staged Switch relay routines with host sockets and fake lwIP/TLS."""
import subprocess
import sys
import tempfile
from pathlib import Path

stage = Path(sys.argv[1])
assert (stage / "include/lwipopts.h").read_bytes() == (
    stage / "library/wg-nx/lwip-relay/include/lwipopts.h"
).read_bytes(), "NetBird and wg-nx compiled with different lwIP settings"
core = (stage / "source/netbird_core.c").read_text()
relay = (stage / "source/relay_client.c").read_text()


def routine(source, start):
    begin = source.index(start)
    return source[begin:source.index("\n}", begin) + 2] + "\n"


fixture = r'''
#include <arpa/inet.h>
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <stdbool.h>
#include <string.h>
#include <unistd.h>
#include "nb_ports.h"
#include "lwipopts.h"
typedef unsigned int u32;
typedef unsigned short u16_t;
typedef int err_t, Result, Thread, ip_addr_t, ip4_addr_t;
#define NB_INFO(...) ((void)0)
#define ERR_MEM -1
#define ERR_OK 0
#define IP_ADDR_ANY NULL
#define R_FAILED(x) ((x)!=0)
#define RELAY_BUF_SIZE 8820
#define wg_mutex_lock(x) ((void)0)
#define wg_mutex_unlock(x) ((void)0)
#define mutexLock(x) ((void)0)
#define mutexUnlock(x) ((void)0)
#define sys_check_timeouts() ((void)0)
#define svcSleepThread(x) ((void)0)
#define ip4addr_aton(x,y) inet_pton(AF_INET,x,y)
#define tcp_sndbuf(x) 8192
#define tcp_nagle_disable(x) ((void)0)
#define TCP_WRITE_FLAG_COPY 1
#define PBUF_TRANSPORT 0
#define PBUF_RAM 0
struct pbuf { void *payload; };
static struct pbuf *pbuf_alloc(int t, u16_t n, int f) {
    struct pbuf *p = malloc(sizeof(*p)+n);
    p->payload = p+1;
    return p;
}
#define pbuf_free free
static int workers, forwarded, writes, output_calls, records, pcbs;
static int g_ws_write_phase, g_ws_write_done;
static bool g_ready = true;
static struct {bool running; char remote_host[64]; NbPorts ports;} g_proxy =
    {true, "100.64.0.1", {.http=47989}};
#define udp_new() (pcbs++, malloc(1))
#define udp_bind(...) ERR_OK
#define udp_recv(...) ((void)0)
#define udp_remove(p) (pcbs--,free(p))
static int destinations[6];
static void udp_sendto(void *pcb, struct pbuf *p, ip_addr_t *addr, uint16_t port) {
    unsigned char channel = *(unsigned char *)p->payload;
    assert(channel < 6);
    destinations[channel] = port;
    ++forwarded;
}
#define threadCreate(...) (++workers, 0)
#define threadStart(x) 0
#define threadWaitForExit(x) ((void)0)
#define threadClose(x) (--workers)
void netbird_proxy_stop_udp(void);
#define tcp_write(...) (writes++, ERR_OK)
#define tcp_output(pcb) (output_calls++ == 0 ? ERR_MEM : ERR_OK)
typedef struct {int ssl;} RelayClient;
#define csrngGetRandomBytes(p,n) memset(p,1,n)
#define relay_buf_get() malloc(RELAY_BUF_SIZE + 8)
#define relay_buf_put free
static unsigned char frame[RELAY_BUF_SIZE+14];
static size_t frame_size;
static size_t max_write;
static int mbedtls_ssl_write(void *ctx,const unsigned char *data,size_t len) {
    records++;
    if (max_write && len > max_write) len = max_write;
    assert(frame_size + len <= sizeof(frame));
    memcpy(frame + frame_size,data,len);
    frame_size += len;
    return len;
}
'''
fixture += core[core.index("#define NETBIRD_MAX_SOCKETS"):core.index("// Abort every leftover")]
fixture += routine(core, "int netbird_send(")
fixture += routine(relay, "static int ws_write(")
# Drive the real writer's recovery branch with a half-open socket, an
# unsuccessful TLS reconnect, a retry and a second loss during the handshake.
fixture += "static atomic_int ice_path; static atomic_bool ice_restart;\n"
fixture += core[core.index("enum { NB_ONLINE"):core.index("static void relay_writer_thread(")]
fixture += r'''
typedef uint64_t u64;
static u64 now_tick, next_reconnect_tick;
static int dials, broken, fail_dial, drop_during_dial;
static RelayClient relay, *g_relay = &relay;
static bool g_login = true;
static char g_selected_relay_url[] = "relay.example";
#define relay_needs_reconnect(rc) broken
#define armGetSystemTick() now_tick
#define relay_stop(rc) ((void)0)
#define relay_start_read_loop(rc) ((void)0)
#define relay_instance_url(rc) NULL
#define remember_relay(url) ((void)0)
static RelayClient *connect_relay_url(const char *url, char *err, size_t n) {
    assert(!strcmp(url, g_selected_relay_url));
    dials++;
    if (drop_during_dial) netbird_link_changed(false);
    broken = 0;
    return fail_dial ? NULL : &relay;
}
static void writer_step(void) {
'''
begin = core.index("int expected = NB_ONLINE;")
fixture += core[begin:core.index("\n        }", begin)] + "\n        }\n}\n"
fixture = "#include <stdatomic.h>\n" + fixture
fixture += core[core.index("typedef struct {", core.index("// UDP RELAY")):core.index("// Fast path: bypass")]
fixture += core[core.index("static void udp_relay_thread("):core.index("// netbird_poll: only")]
fixture += r'''
int main(void) {
    writer_step();
    assert(!dials && !netbird_recovering());
    netbird_link_changed(false);
    writer_step();
    assert(!dials && netbird_recovering());
    fail_dial = 1;
    netbird_link_changed(true);
    writer_step();
    writer_step();
    assert(dials == 1 && netbird_recovering());
    now_tick += 5ULL * 19200000ULL;
    fail_dial = 0;
    writer_step();
    assert(dials == 2 && !netbird_recovering());
    broken = drop_during_dial = 1;
    now_tick += 5ULL * 19200000ULL;
    writer_step();
    now_tick += 5ULL * 19200000ULL;
    writer_step();
    assert(dials == 3 && netbird_recovering());
    drop_during_dial = 0;
    netbird_link_changed(true);
    writer_step();
    assert(dials == 4 && !netbird_recovering());
    puts("relay recovery passed");
    int fail = MEM_SIZE < 256*1024 || MEMP_NUM_TCP_PCB < 64;
    printf("lwIP heap %d, TCP slots %d\n", MEM_SIZE, MEMP_NUM_TCP_PCB);
    g_socks[0].pcb = (void*)1;
    g_socks[0].connected = true;
    assert(netbird_send(0,"request",7)==7);
    printf("tcp_write calls after temporary output failure: %d\n",writes);
    fail |= writes != 1 || output_calls < 2;
    RelayClient rc = {0};
    unsigned char packet[RELAY_BUF_SIZE] = {5};
    const int sizes[] = {2, 125, 126, 1500, RELAY_BUF_SIZE};
    for(size_t j=0;j<sizeof(sizes)/sizeof(sizes[0]);j++) {
        int len = sizes[j];
        frame_size = records = 0;
        assert(ws_write(&rc,packet,len)==0);
        int header = len<126 ? 2 : 4;
        assert(frame_size == len+header+4 && frame[0]==0x82 && (frame[1]&128));
        assert((header==2 ? frame[1]&127 : (frame[2]<<8)+frame[3])==len);
        for(int i=0;i<len;i++)
            assert((frame[header+4+i]^frame[header+(i%4)])==packet[i]);
        fail |= records!=1;
    }
    printf("TLS writes per relay frame: %d\n",records);
    max_write = 35;
    frame_size = records = 0;
    assert(ws_write(&rc,packet,1500)==0 && records>1 && frame_size==1508);
    assert(ws_write(&rc,packet,RELAY_BUF_SIZE+1)<0);

    int client = socket(AF_INET,SOCK_DGRAM,0);
    struct sockaddr_in dst = {.sin_family=AF_INET,.sin_addr.s_addr=htonl(INADDR_LOOPBACK)};
    dst.sin_port = htons(g_udp_ports[3]);
    assert(bind(client,(struct sockaddr*)&dst,sizeof(dst))==0);
    assert(netbird_proxy_start_udp(g_proxy.remote_host)<0);
    assert(!workers && !pcbs);
    close(client);
    client = socket(AF_INET,SOCK_DGRAM,0);
    for(int attempt=0;attempt<2;attempt++) {
        assert(netbird_proxy_start_udp(g_proxy.remote_host)==0);
        printf("UDP workers competing with RTSP: %d\n",workers);
        fail |= workers!=1 || pcbs!=6;
        forwarded = 0;
        nb_advertised_port(&g_proxy.ports,47998,51000+attempt);
        for(unsigned char i=0;i<UDP_RELAY_COUNT;++i) {
            dst.sin_port = htons(g_udp_ports[i]);
            assert(sendto(client,&i,1,0,(struct sockaddr*)&dst,sizeof(dst))==1);
        }
        for(int i=0;i<UDP_RELAY_COUNT;++i) {
            udp_forward_packet(&g_udp_relays[i]);
            assert(g_udp_relays[i].client_port!=0);
            assert(destinations[i]==(i==0 ? 51000+attempt : g_udp_ports[i]));
        }
        assert(forwarded==6);
        netbird_proxy_stop_udp();
        assert(!workers && !pcbs);
    }
    close(client);
    return fail;
}
'''
platform = (stage / "library/wg-nx/src/platform_switch.c").read_text()
ring = r'''
#include <assert.h>
#include <stdint.h>
#include <string.h>
typedef int Mutex;
#define mutexLock(x) ((void)(x))
#define mutexUnlock(x) ((void)(x))
#define svcSleepThread(x) ((void)(x))
#define wg_time_now() 0
#define WG_ERR_TIMEOUT -1
'''
ring += platform[platform.index("static void (*g_relay_send)"):platform.index("int wg_socket_open")]
ring += "static int take(void *buf, size_t len, int timeout_ms) {\n"
ring += platform[platform.index("uint64_t deadline", platform.index("int wg_socket_recv")):
                 platform.index("struct pollfd", platform.index("int wg_socket_recv"))]
ring += r'''
int main(void) {
    atomic_store(&g_write,UINT32_MAX-8);
    wg_set_relay_send(NULL);
    for (unsigned i=0;i<=RING_SLOTS;i++) wg_relay_input(&i,sizeof i);
    assert(wg_ring_drops()==1);
    unsigned value;
    for (unsigned i=0;i<RING_SLOTS;i++) {
        assert(take(&value,sizeof value,0)==sizeof value);
        assert(value==i);
    }
    assert(take(&value,sizeof value,0)==WG_ERR_TIMEOUT);
    return 0;
}
'''
with tempfile.TemporaryDirectory() as tmp:
    exe = Path(tmp) / "ring"
    subprocess.run(["cc", "-x", "c", "-", "-o", exe], input=ring, text=True, check=True)
    subprocess.run([exe], check=True)
    print("WireGuard overflow and counter wrap passed")
    exe = Path(tmp) / "launch"
    subprocess.run(["cc", "-I", stage / "library/wg-nx/lwip-relay/include", "-I", stage / "include",
                    "-x", "c", "-", "-o", exe], input=fixture, text=True, check=True)
    sys.exit(subprocess.run([exe]).returncode)
