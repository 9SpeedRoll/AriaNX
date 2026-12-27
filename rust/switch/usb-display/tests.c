#include "ncm.h"
#include "bulk.h"
#include <assert.h>
#include <stdio.h>

typedef uint8_t Byte;
static Byte f[FRAME_SIZE], r[FRAME_SIZE], block[NTB_SIZE];
static Link link;
static const Byte client[] = {2, 0, 0, 0, 0, 2};
static const Byte server[] = {2, 0, 0, 0, 0, 1};
static const Byte addresses[] = {192, 168, 247, 2, 192, 168, 247, 1};

static unsigned checksum(const Byte *p, size_t len, unsigned total) {
    for (size_t i = 0; i < len; i++)
        total += p[i] << (i % 2 ? 0 : 8);
    while (total > 65535)
        total = (total >> 16) + (total & 65535);
    return total ^ 65535;
}

static void set16(Byte *p, unsigned v) {
    p[0] = (Byte)(v >> 8);
    p[1] = (Byte)v;
}
static size_t udp(bool lease, const void *payload, size_t n) {
    memset(f, 0, sizeof f);
    memcpy(f, server, 6);
    memcpy(f + 6, client, 6);
    f[12] = 8;
    f[14] = 69;
    set16(f + 16, 28 + (unsigned)n);
    f[22] = 64;
    f[23] = 17;
    if (lease) {
        memset(f, 255, 6);
        memset(f + 30, 255, 4);
    } else
        memcpy(f + 26, addresses, 8);
    set16(f + 24, checksum(f + 14, 20, 0));
    set16(f + 34, lease ? 68 : 53782);
    set16(f + 36, lease ? 67 : 49371);
    set16(f + 38, 8 + (unsigned)n);
    memcpy(f + 42, payload, n);
    return n + 42;
}

static size_t dhcp(unsigned type, Byte last) {
    Byte boot[300] = {1, 1, 6, 0, 1, 2, 3, 4};
    memcpy(boot + 28, client, 6);
    Byte opts[] = {99, 130, 83, 99, 53, 1, (Byte)type, 50, 4, 192, 168, 247, last, 255};
    memcpy(boot + 236, opts, sizeof opts);
    return udp(true, boot, sizeof boot);
}

static void verify_udp(size_t n) {
    assert(!checksum(r + 14, 20, 0));
    assert(!checksum(r + 34, n - 34, 65535 - checksum(r + 26, 8, 0) + 17 + (unsigned)n - 34));
}

static void test_neighbors(void) {
    Byte arp[] = {0, 1, 8, 0, 6, 4, 0, 1};
    memset(f, 0, sizeof f);
    memset(f, 255, 6);
    memcpy(f + 6, client, 6);
    set16(f + 12, 0x806);
    memcpy(f + 14, arp, sizeof arp);
    memcpy(f + 22, client, 6);
    memcpy(f + 28, addresses, 4);
    memcpy(f + 38, addresses + 4, 4);
    assert(reply_frame(&link, 11, f, 42, r) == 60);
    assert(r[21] == 2 && !memcmp(r + 22, server, 6) && !memcmp(r + 28, addresses + 4, 4));
    assert(!memcmp(r + 32, client, 6) && !memcmp(r + 38, addresses, 4));
    f[41] = 3;
    assert(!reply_frame(&link, 11, f, 42, r));

    size_t n = udp(false, "ping!", 5);
    f[23] = 1;
    set16(f + 24, 0);
    set16(f + 24, checksum(f + 14, 20, 0));
    set16(f + 34, 0x800);
    set16(f + 36, 0);
    set16(f + 36, checksum(f + 34, 13, 0));
    assert(reply_frame(&link, 11, f, n, r) == 60);
    assert(!r[34] && !checksum(r + 34, 13, 0) && !memcmp(r + 42, "ping!", 5));
    f[44] ^= 1;
    assert(!reply_frame(&link, 11, f, n, r));
    puts("ARP target filtering and ICMP echo passed");
}

static void test_link(void) {
    const char msg[] = "ARIANX/1 OFFER 0123456789abcdef 47989";
    size_t n = udp(false, msg, sizeof msg - 1);
    assert(!reply_frame(&link, 1, f, n, r));
    n = dhcp(1, 2);
    assert(reply_frame(&link, 2, f, n, r) == 342 && r[284] == 2 && !link.lease_until);
    verify_udp(342);
    n = dhcp(3, 3);
    assert(reply_frame(&link, 3, f, n, r) == 342 && r[284] == 6 && !link.lease_until);
    n = dhcp(3, 2);
    f[283] = 255;
    assert(!reply_frame(&link, 4, f, n, r));
    n = dhcp(3, 2);
    assert(reply_frame(&link, 5, f, n, r) == 342 && r[284] == 5 && link.lease_until == 3605);
    assert(!memcmp(r + 58, addresses, 4));
    const Byte options[] = {53, 1, 5,  54, 4, 192, 168, 247, 1,   51,  4,
                            0,  0, 14, 16, 1, 4,   255, 255, 255, 252, 255};
    assert(!memcmp(r + 282, options, sizeof options));
    verify_udp(342);
    f[11] = f[75] = 3;
    assert(!reply_frame(&link, 6, f, n, r));
    n = dhcp(3, 2);
    memcpy(f + 54, addresses, 4);
    f[285] = 255;
    assert(reply_frame(&link, 7, f, n, r) == 342 && link.lease_until == 3607);
    const char *wrong[] = {"ARIANX/1 OFFER 0123456789abcdeF 80",
                           "ARIANX/1 OFFER 0123456789abcdef 80\n",
                           "ARIANX/1 OFFER 0123456789abcdef 65536",
                           "ARIANX/1 OFFER 0123456789abcdef 0", "ARIANX/1 OFFER 123 80"};
    for (unsigned i = 0; i < sizeof wrong / sizeof *wrong; i++) {
        n = udp(false, wrong[i], strlen(wrong[i]));
        assert(!reply_frame(&link, 8, f, n, r) && !link.candidate_port);
    }
    n = udp(false, msg, sizeof msg - 1);
    for (size_t i = 0; i < n; i++)
        assert(!reply_frame(&link, 9, f, i, r));
    f[11] = 3;
    assert(!reply_frame(&link, 9, f, n, r));
    f[11] = 2;
    f[40] = 1;
    assert(!reply_frame(&link, 9, f, n, r));
    f[40] = 0;
    set16(f + 40, checksum(f + 34, n - 34, 65535 - checksum(f + 26, 8, 0) + 17 + (unsigned)n - 34));
    for (int i = 0; i < 3; i++) {
        assert(reply_frame(&link, 10, f, n, r) == 71);
        verify_udp(71);
        assert(!memcmp(r + 34, f + 36, 2) && !memcmp(r + 36, f + 34, 2));
        assert(!memcmp(r + 42, "ARIANX/1 ACK 0123456789abcdef", 29));
        assert(link.candidate_port == 47989);
    }
    test_neighbors();
    n = udp(false, msg, sizeof msg - 1);
    assert(!reply_frame(&link, 3607, f, n, r) && !link.candidate_port);
    puts("DHCP, renewal, isolation, discovery, retry and expiry passed");
}

static unsigned count;
static bool accept(const Byte *p, size_t n) {
    assert(n == 60 && *p == 99);
    count++;
    return true;
}

static void test_ncm(void) {
    Byte desc[64];
    for (unsigned packet = 64; packet <= 1024; packet = packet == 64 ? 512 : packet * 2) {
        size_t c = control_descriptors(desc, 4, packet == 1024);
        assert(c == (packet == 1024 ? 59 : 53));
        assert(desc[1] == 11 && desc[13] == 2 && desc[14] == 13 && desc[30] == 4);
        size_t d = data_descriptors(desc, packet);
        assert(d == (packet == 1024 ? 44 : 32));
        assert(desc[4] == 0 && desc[12] == 1 && desc[13] == 2 && desc[20] == 2);
        assert(desc[22] + 256u * desc[23] == packet);
    }
    assert(sizeof parameters == 28 && parameters[5] * 256 == NTB_SIZE);
    block[30] = 99;
    size_t n = write_ntb(block, 60, 42);
    for (size_t i = 0; i < n; i++)
        assert(!read_ntb(block, i, accept));
    assert(read_ntb(block, n, accept) && count == 1);
    block[30] = 0;
    block[16] = 20;
    block[8] = 154;
    block[20] = 34;
    block[34] = block[94] = 99;
    block[24] = 93;
    block[26] = 60;
    assert(!read_ntb(block, 154, accept) && count == 1);
    block[24] = 94;
    assert(read_ntb(block, 154, accept) && count == 3);
    block[10] = 255;
    assert(!read_ntb(block, 154, accept));
    puts("USB descriptors and single/multiple datagram NTB16 passed");
}

void test_control(void);

static void test_bulk(void) {
    uint8_t d[35];
    for (unsigned packet = 64; packet <= 1024; packet = packet == 64 ? 512 : packet * 2) {
        size_t n = bulk_descriptors(d, packet);
        assert(n == (packet == 1024 ? 35u : 23u));
        assert(!memcmp(d, (uint8_t[]){9,4,0,0,2,255,65,1,0}, 9));
        unsigned step = packet == 1024 ? 13 : 7;
        for (unsigned i = 0; i < 2; ++i) {
            uint8_t *ep = d + 9 + step * i;
            assert(ep[0] == 7 && ep[1] == 5 && ep[2] == (i ? 0x81 : 1) && ep[3] == 2);
            assert((unsigned)(ep[4] | ep[5] << 8) == packet);
            if (packet == 1024) assert(ep[7] == 6 && ep[8] == 48);
        }
    }
    uint8_t bos[BOS_SIZE], os[WINUSB_SIZE + 1];
    for (int winusb = 0; winusb < 2; ++winusb) {
        size_t n = bulk_bos(bos, winusb), at = 5;
        unsigned caps = 0;
        assert(n == (winusb ? 50u : 22u) && bos[2] == n && !bos[3]);
        for (; at < n; at += bos[at], ++caps) assert(bos[at] && bos[at + 1] == 16);
        assert(at == n && caps == bos[4]);
    }
    // Walk the set as Windows does. Every length has to add up.
    memset(os, 0xcc, sizeof os);
    assert(winusb_descriptors(os) == WINUSB_SIZE && os[WINUSB_SIZE] == 0xcc);
    assert(bos[46] == WINUSB_SIZE && bos[48] == WINUSB_REQUEST && os[8] == WINUSB_SIZE);
    assert(!memcmp(bos + 42, os + 4, 4));
    unsigned types = 0;
    size_t at = 0;
    for (; at < WINUSB_SIZE; at += os[at]) types = types * 10 + os[at + 2];
    assert(at == WINUSB_SIZE && types == 34 && !memcmp(os + 14, "WINUSB\0", 8));
    const uint8_t *name = os + 38, *value = name + 44;
    assert(os[36] == 42 && value[-2] == 80 && name[0] == 'D' && name[38] == 's' && !name[40]);
    assert(value[0] == '{' && value[74] == '}' && !value[76] && !value[78] && value + 80 == os + WINUSB_SIZE);
    uint32_t post = LOAD_SIZE;
    uint8_t ping[33] = "ARIAUSB1PING0123456789abcdefghij", pong[32];
    assert(!bulk_reply(ping, 31, pong, &post) && !bulk_reply(ping, 33, pong, &post));
    assert(bulk_reply(ping, 32, pong, &post));
    assert(!memcmp(pong, "ARIAUSB1PONG0123456789abcdefghij", 32));
    assert(!bulk_reply(pong, 32, ping, &post));
    static uint8_t load[LOAD_SIZE] = "ARIAUSB1PING0123456789abcdefghij";
    assert(!bulk_reply(load, LOAD_SIZE - 1, pong, &post));
    assert(bulk_reply(load, LOAD_SIZE, pong, &post));
    assert(!memcmp(pong, "ARIAUSB1PONG0123456789abcdefghij", 32));
    memcpy(load + 8, "CAPS", 4);
    assert(!bulk_reply(load, LOAD_SIZE, pong, &post));
    assert(bulk_reply(load, 32, pong, &post));
    assert(!memcmp(pong, "ARIAUSB1L16K0123456789abcdefghij", 32));
    // Each larger size applies to the next receive, and only to matching loads.
    static uint8_t big[LOAD_MAX + 1];
    const struct { const char *tag; uint32_t size; } sizes[] = {
        {"L32K", 32768}, {"L64K", 65536}, {"L128", LOAD_MAX}};
    for (unsigned i = 0; i < 3; ++i) {
        memcpy(big, "ARIAUSB1PING0123456789abcdefghij", 32);
        memcpy(big + 8, sizes[i].tag, 4);
        assert(bulk_reply(big, 32, pong, &post) && post == sizes[i].size);
        assert(!memcmp(pong, big, 32));
        memcpy(big + 8, "PING", 4);
        assert(bulk_reply(big, post, pong, &post) && post == sizes[i].size);
        assert(!memcmp(pong, "ARIAUSB1PONG0123456789abcdefghij", 32));
        assert(!bulk_reply(big, post - 1, pong, &post) && post == LOAD_SIZE);
        assert(!bulk_reply(big, sizes[i].size, pong, &post) && post == LOAD_SIZE);
        memcpy(big + 8, sizes[i].tag, 4);
        assert(bulk_reply(big, 32, pong, &post) && post == sizes[i].size);
        memcpy(big + 8, "CAPS", 4);
        assert(bulk_reply(big, 32, pong, &post) && post == LOAD_SIZE);
        memcpy(big + 8, sizes[i].tag, 4);
        assert(bulk_reply(big, 32, pong, &post));
        memcpy(big + 8, "PING", 4);
        assert(bulk_reply(big, 32, pong, &post) && post == LOAD_SIZE);
    }
    puts("USB bulk descriptors, packet length, magic and echo passed");
}

void test_worker(void);

int main(void) {
    test_worker();
    test_bulk();
    assert(resume_after_reset(1, false, false));
    assert(resume_after_reset(2, false, false));
    assert(!resume_after_reset(3, false, false));
    assert(!resume_after_reset(1, true, false));
    assert(!resume_after_reset(1, false, true));
    test_control();
    test_ncm();
    test_link();
    return 0;
}
