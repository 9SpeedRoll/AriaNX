"""Exercise common-C's staged RTSP TCP loop with a delayed proxy FIN."""
import subprocess
import sys
import tempfile
from pathlib import Path

rtsp = (Path(sys.argv[1]) / "src/RtspConnection.c").read_text()
test = r'''
#include <assert.h>
#include <errno.h>
#include <poll.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <arpa/inet.h>
#define BE32 ntohl
#define SOCK_RET int
#define SOCKET_ERROR -1
#define INVALID_SOCKET -1
#define RTSP_CONNECT_TIMEOUT_SEC 10
#define RTSP_RECEIVE_TIMEOUT_SEC 15
#define RTSP_RETRY_DELAY_MS 500
#define MAX_RTSP_RESPONSE_SIZE (1024 * 1024)
#define connectTcpSocket(...) 3
#define closeSocket(x) ((void)0)
#define LastSocketError() EIO
#define PltSleepMs(x) ((void)0)
#define enableNoDelay(x) ((void)0)
#define sendMtuSafe(...) 0
#define extendBuffer realloc
#define Limelog(...) ((void)0)
#define sealRtspMessage(...) malloc(1)
typedef void *PRTSP_MESSAGE;
static int sock, pos, available, checked;
static bool encryptedRtspEnabled, loopbackRtsp, ConnectionInterrupted;
static unsigned char wire[64];
static int pollSockets(struct pollfd *fds,int count,int timeout) {
    return pos < available; // No FIN before the timeout
}
static int readChunk(int fd,char *dst,int max,int flags) {
    int n = available-pos;
    if(n>7) n=7;
    memcpy(dst,wire+pos,n);
    pos+=n;
    return n;
}
#define recv readChunk
static bool unsealRtspMessage(char *data,int n,PRTSP_MESSAGE response) {
    ++checked;
    return n==60 && !memcmp(data,wire,60);
}
'''
test += rtsp[rtsp.index("#define ENCRYPTED_RTSP_BIT"):rtsp.index("static char* sealRtspMessage")]
test += rtsp[rtsp.index("static bool transactRtspMessageTcp"):rtsp.index("static bool transactRtspMessage(")]
test += r'''
int main(void) {
    uint32_t word = htonl(ENCRYPTED_RTSP_BIT | (60-sizeof(ENC_RTSP_HEADER)));
    memcpy(wire,&word,sizeof(word));
    for(int i=0;i<5;i++) {
        int error;
        available = i==1 ? 59 : i==2 ? 61 : 60;
        pos = checked = 0;
        loopbackRtsp = i!=3;
        encryptedRtspEnabled = i!=4;
        bool ok = transactRtspMessageTcp(NULL,NULL,&error);
        if (i==0 && !ok) {
            printf("FAIL: complete encrypted reply timed out awaiting proxy FIN (%d)\n",error);
            return 1;
        }
        assert(ok == (i==0));
        assert(checked == (i==0));
    }
    puts("RTSP fragmented reply, delayed FIN, short/oversized frames and direct/plain fallback passed");
}
'''
with tempfile.TemporaryDirectory() as tmp:
    exe = Path(tmp) / "rtsp"
    subprocess.run(["cc", "-x", "c", "-", "-o", exe], input=test, text=True, check=True)
    sys.exit(subprocess.run([exe]).returncode)
