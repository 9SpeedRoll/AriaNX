#include "switch.h"
#include "../../stream-sockets.h"

#ifdef COMPARE_BOREALIS
#include "../../../../extern/borealis/library/lib/platforms/switch/switch_wrapper.c"
#endif

int main(void) {
    SocketInitConfig expected = defaults;
    expected.num_bsd_sessions = 12;
    expected.sb_efficiency = 8;
    assert(open_stream_sockets() == 0 && calls == 1);
    assert(memcmp(&observed, &expected, sizeof(expected)) == 0);
#ifdef COMPARE_BOREALIS
    const AppletType modes[] = {AppletType_Application, AppletType_SystemApplication};
    for (unsigned i = 0; i < 2; ++i) {
        mode = modes[i];
        calls = 0;
        memset(&observed, 0, sizeof(observed));
        userAppInit();
        assert(calls == 1 && memcmp(&observed, &expected, sizeof(expected)) == 0);
        userAppExit();
    }
#endif
    calls = 0;
    result = 0x12345;
    assert(open_stream_sockets() == result && calls == 1);
    return 0;
}
