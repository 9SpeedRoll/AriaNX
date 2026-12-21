// Host regression for absent, legacy and v6 NetBird NX services.
#include <assert.h>
#include <stdbool.h>
#include <stdint.h>
typedef uint8_t u8;
typedef uint32_t u32;
typedef uint64_t u64;
typedef int Service, Result, SmServiceName;
static int ts_present, ts_closes;
static u32 flags = 1, state = 3, stalled;
static int present_flag, version, queries, closes, path;
static u64 request_seen;
#define R_FAILED(x) ((x) != 0)
#define R_SUCCEEDED(x) ((x) == 0)
#define smInitialize() 0
#define smExit() ((void)0)
#define smEncodeName(n) ((n)[0] == 't' ? 2 : 1)
#define tipcDispatchInOut(s, cmd, name, out) ((void)(name), (out) = (name) == 2 ? ts_present : present_flag, 0)
#define smGetService(s, n) (*(s) = smEncodeName(n), 0)
#define serviceIsActive(s) (*(s))
#define serviceDispatchOut(s, cmd, out) ((out)[0] = *(s) == 2 ? 3 : version, (out)[1] = state, (out)[2] = 0x01004064, (out)[5] = flags, (out)[8] = stalled, 0)
#define serviceDispatchInOut(s, cmd, in, out) (assert((cmd) == 7), queries++, request_seen = (in), (out).path = path, 0)
#define serviceClose(s) (*(s) == 2 ? ++ts_closes : ++closes)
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
    flags = 0;
    assert(!artemis_nbx_query(ip, false, &info));
    flags = 9;
    assert(!artemis_nbx_query(ip, false, &info));
    flags = 1;
    stalled = 1;
    assert(!artemis_nbx_query(ip, false, &info));
    stalled = 0;
    state = 4;
    assert(!artemis_nbx_query(ip, false, &info));
    state = 3;
    ts_present = 1;
    assert(artemis_nbx_query(ip, false, &info) && info.path == 2 && !ts_closes);
    path = 0;
    assert(artemis_nbx_query(ip, false, &info) && info.path == 4 && ts_closes == 1);
    assert(!artemis_nbx_query(ip, true, &info));
    assert(!artemis_nbx_query(0x0101a8c0, false, &info));
    assert(!artemis_nbx_query(0x01004064, false, &info));
    flags = 9;
    assert(!artemis_nbx_query(ip, false, &info));
    flags = 0;
    assert(!artemis_nbx_query(ip, false, &info));
    flags = 1;
    state = 4;
    assert(!artemis_nbx_query(ip, false, &info));
    state = 3;
    stalled = 1;
    assert(!artemis_nbx_query(ip, false, &info));
    assert(!artemis_nx_available());
    stalled = 0;
    present_flag = 0;
    assert(artemis_nx_available());
    flags = 9;
    assert(!artemis_nx_available());
    flags = 1;
    ts_present = 0;
    assert(!artemis_nx_available());
    present_flag = 1;
    version = 5;
    assert(!artemis_nx_available());
    version = 6;
    int before = queries;
    assert(artemis_nx_available() && queries == before);
    state = 4;
    assert(!artemis_nx_available());
    assert(!artemis_adaptive_buffer());
    artemis_set_adaptive_buffer(true);
    assert(artemis_adaptive_buffer());
    artemis_set_adaptive_buffer(false);
    assert(!artemis_adaptive_buffer());
}
