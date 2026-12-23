#include "../network_trace.h"
#include <assert.h>
#include <stdio.h>

static void frame(uint32_t n) {
    netBegin(n, 100);
    netBlock(50, 48, 120, 4);
    netBlock(40, 39, 180, 6);
    ariaNetworkAssembled(n, 9000, 31, 200);
}

int main(void) {
    uint64_t row[NET_FIELDS];
    uint32_t lost = 0;
    uint32_t id = ariaNetworkStart();
    frame(42);
    assert(ariaNetworkDrain(id, row, 1, &lost, 0) == 1);
    uint64_t expected[] = {42, 9000, 3100, 100, 180, 200, 90, 3, 10};
    assert(!memcmp(row, expected, sizeof(expected)));
    netBegin(43, 300);
    netBlock(2, 2, 310, 0);
    assert(!ariaNetworkDrain(id, row, 1, &lost, 1));
    id = ariaNetworkStart();
    ariaNetworkAssembled(43, 9100, 0, 320);
    assert(!ariaNetworkDrain(id, row, 1, &lost, 0));
    for (unsigned i = 0; i < NET_RING+5; ++i) frame(i);
    assert(ariaNetworkDrain(id, row, 1, &lost, 1) == 1);
    assert(lost == NET_RING+4 && row[0] == 0);
    frame(999);
    assert(!netFrame.session);
    puts("Network capture, multi-block FEC, cancellation and overflow passed");
}
