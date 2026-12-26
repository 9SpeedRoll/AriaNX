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
    assert(!ariaNetworkStartV2(9));
    ariaNetworkSource(1392, 0);
    uint32_t id = ariaNetworkStartV2(NET_FIELDS);
    ariaNetworkRead(70, 1400);
    netBegin(42, 100);
    ariaNetworkRead(6, 1392);
    netBlock(2, 2, 120, 0);
    ariaNetworkRead(20, 0);
    ariaNetworkRead(11, 1392);
    ariaNetworkRead(3, 1200);
    netBlock(2, 1, 180, 6);
    ariaNetworkAssembled(42, 9000, 31, 200);
    assert(ariaNetworkDrain(id, row, 1, &lost, 0) == 1);
    uint64_t expected[] = {42, 9000, 3100, 100, 180, 200, 4, 1, 6,
                           70, 110, 4, 1, 20, 1392, 0};
    assert(sizeof(row) == sizeof(expected));
    assert(!memcmp(row, expected, sizeof(expected)));
    // A single-packet frame has no calls inside its span. The wait
    // for that packet belongs entirely to the inter-frame interval.
    ariaNetworkRead(60, 500);
    netBegin(43, 300);
    netBlock(1, 1, 301, 0);
    ariaNetworkAssembled(43, 9100, 0, 315);
    assert(ariaNetworkDrain(id, row, 1, &lost, 0) == 1);
    assert(row[9] - expected[10] == 60 && row[10] == row[9]);
    assert(!row[11] && !row[12] && !row[13]);
    netBegin(44, 320);
    netBlock(2, 2, 330, 0);
    assert(!ariaNetworkDrain(id, row, 1, &lost, 1));
    id = ariaNetworkStartV2(NET_FIELDS);
    ariaNetworkAssembled(44, 9200, 0, 340);
    assert(!ariaNetworkDrain(id, row, 1, &lost, 0));
    ariaNetworkSource(1024, 1);
    // Drop an incomplete frame. Carry cumulative time but no old peak
    // or call count into the next frame.
    netBegin(98, 10);
    ariaNetworkRead(30, 1024);
    frame(99);
    assert(ariaNetworkDrain(id, row, 1, &lost, 0) == 1);
    assert(row[9] == 30 && row[10] == 30 && !row[11] && !row[13]);
    assert(row[14] == 1024 && row[15] == 1);
    for (unsigned i = 0; i < NET_RING+5; ++i) frame(i);
    assert(ariaNetworkDrain(id, row, 1, &lost, 1) == 1);
    assert(lost == NET_RING+4 && row[0] == 0);
    frame(999);
    assert(!netFrame.session);
    puts("Network capture, multi-block FEC, cancellation and overflow passed");
}
