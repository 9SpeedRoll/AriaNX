// Host regression for absent, legacy and v6 NetBird NX services.
#include <assert.h>
#include <stdbool.h>
#include <stdint.h>
typedef uint8_t u8;
typedef uint32_t u32;
typedef uint64_t u64;
typedef int Service, Result, SmServiceName;
static int present_flag, version, queries, closes, path;
static u64 request_seen;
#define R_FAILED(x) ((x) != 0)
#define R_SUCCEEDED(x) ((x) == 0)
#define smInitialize() 0
#define smExit() ((void)0)
#define smEncodeName(n) 1
#define tipcDispatchInOut(s,cmd,name,out) ((void)(name), (out) = present_flag, 0)
#define smGetService(s,n) (*(s) = 1, 0)
#define serviceIsActive(s) (*(s))
#define serviceDispatchOut(s,cmd,out) ((out)[0] = version, 0)
#define serviceDispatchInOut(s,cmd,in,out) (assert((cmd) == 7), queries++, request_seen = (in), (out).path = path, 0)
#define serviceClose(s) (++closes)
#include "../nbx.h"
int main(void) {
    NbxStreamInfo info = {0};
    u32 ip = 0x02004064;
    assert(!artemis_nbx_query(ip, false, &info) && !queries && !closes);
    present_flag = 1;
    version = 5;
    assert(!artemis_nbx_query(ip, false, &info) && !queries && closes == 1);
    version = 6;
    assert(!artemis_nbx_query(ip, false, &info) && queries == 1 && request_seen == ip);
    path = 2;
    assert(artemis_nbx_query(ip, true, &info) && info.path == 2);
    assert(request_seen == ((1ULL << 32) | ip) && closes == 3);
}
