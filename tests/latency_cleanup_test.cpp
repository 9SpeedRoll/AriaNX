#include "LatencyDiagnostics.hpp"
#include <cassert>
#include <vector>

static std::vector<int> events;
static bool fail;
extern "C" int LiSendKeyboardEvent(short key, char action, char) {
    if (fail) return -1;
    events.push_back(action == KEY_ACTION_DOWN ? key : -key);
    return 0;
}

int main() {
    using namespace artemis::latency;
    assert(releaseHeld() && events.empty());
    sendKey(65, KEY_ACTION_DOWN, 0);
    sendKey(65, KEY_ACTION_DOWN, 0);
    sendKey(66, KEY_ACTION_DOWN, 0);
    sendKey(66, KEY_ACTION_UP, 0);
    fail = true;
    assert(!releaseHeld() && keyErrors == 1 && held.test(65));
    fail = false;
    assert(releaseHeld() && releaseHeld());
    assert(events == std::vector<int>({65, 65, 66, -66, -65}));
    assert(cleanups == 4 && releases == 1);
}
