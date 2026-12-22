// PC only. Exercise the actual deadline loop with deterministic kernel calls.
#include <assert.h>
#include <stdbool.h>
#include <stdint.h>

#define ARIA_TRACE_TEST
typedef uint64_t u64;
typedef uint32_t u32, Handle;
enum { InfoType_IdleTickCount, InfoType_ThreadTickCount, INVALID_HANDLE = 0,
       TickCountInfo_Total = 9 };
#define R_FAILED(rc) ((rc) != 0)
static struct { Handle handle; } self;
#define threadGetSelf() (&self)
static u64 clock_tick;
static int sleeps;
static u64 armGetSystemTick(void) { return clock_tick; }
static u64 armTicksToNs(u64 ticks) { return ticks * 1000; }
static void svcSleepThread(u64 ns) {
    clock_tick += ns / 1000;
    if (++sleeps == 201 && self.handle == 2) clock_tick += 105000;
}
static u32 svcGetInfo(u64 *value, int id, Handle handle, u64 sub) {
    if (id == InfoType_IdleTickCount) {
        assert(handle == 0 && sub + 1 == self.handle);
        *value = clock_tick / 4;
    } else {
        assert(handle == self.handle && sub == TickCountInfo_Total);
        if (self.handle == 3) return 123;
        *value = clock_tick / 1000;
    }
    return 0;
}
#include "main.c"

int main(void) {
    memcpy(dump.magic, "ARIAT01", 8);
    dump.frequency = 1000000;
    dump.period = dump.frequency / HZ;
    dump.start = dump.frequency * 10;
    for (unsigned i = 0; i < CORES; ++i) {
        clock_tick = sleeps = 0;
        self.handle = i + 1;
        Lane *lane = &dump.lanes[i];
        lane->core = i;
        sample(lane);
        assert(lane->count == (i == 1 ? 1799u : 1801u));
        assert(lane->cpu_error == (i == 2 ? 123u : 0u));
    }
    FILE *fp = fopen("synthetic.bin", "wb");
    if (!fp || fwrite(&dump, sizeof dump, 1, fp) != 1) return 1;
    return fclose(fp);
}
