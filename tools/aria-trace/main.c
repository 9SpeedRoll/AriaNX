// One manually launched, bounded capture. No debugger or app-side hooks.
#include <stdio.h>
#include <string.h>
#ifndef ARIA_TRACE_TEST
#include <switch.h>
#include <stdalign.h>

u32 __nx_applet_type = AppletType_None;
u32 __nx_fs_num_sessions = 1;
static alignas(4096) char heap[192 * 1024];

void __libnx_initheap(void) {
    extern char *fake_heap_start, *fake_heap_end;
    fake_heap_start = heap;
    fake_heap_end = heap + sizeof heap;
}

void __appInit(void) {}
void __appExit(void) {}
#endif

enum { CORES = 4, HZ = 20, SECONDS = 90, ROWS = HZ * SECONDS + 1 };
typedef struct {
    u64 tick, idle, cpu;
} Sample;
typedef struct {
    u32 core, count, error, cpu_error;
    Sample rows[ROWS];
} Lane;
typedef struct {
    char magic[8];
    u64 frequency, start, period;
    Lane lanes[CORES];
} Dump;
_Static_assert(sizeof(Dump) == 32 + CORES * (16 + ROWS * 24), "dump layout");

static Dump dump;
#ifndef ARIA_TRACE_TEST
static Thread workers[CORES];
#endif

static void sample(void *arg) {
    Lane *lane = arg;
    Handle thread = threadGetSelf()->handle;
    u64 end = dump.start + (ROWS - 1) * dump.period;
    u64 due = dump.start;
    while (lane->count < ROWS && due <= end) {
        u64 now;
        while ((now = armGetSystemTick()) < due)
            svcSleepThread(armTicksToNs(due - now) + 1);
        if (now >= end + dump.period) break;
        Sample *s = &lane->rows[lane->count];
        s->tick = now;
        // Asking for this exact core also verifies thread affinity.
        lane->error = svcGetInfo(&s->idle, InfoType_IdleTickCount, INVALID_HANDLE, lane->core);
        if (R_FAILED(lane->error)) break;
        if (!lane->cpu_error)
            lane->cpu_error = svcGetInfo(&s->cpu, InfoType_ThreadTickCount,
                                         thread, TickCountInfo_Total);
        lane->count++;
        // Skip deadlines missed while asleep or descheduled. Never replay a burst.
        due = dump.start + ((armGetSystemTick() - dump.start) / dump.period + 1) * dump.period;
    }
}

#ifndef ARIA_TRACE_TEST
static int save(void) {
    if (R_FAILED(smInitialize())) return 1;
    if (R_FAILED(fsInitialize())) { smExit(); return 2; }
    int result = 3;
    if (R_SUCCEEDED(fsdevMountSdmc())) {
        char path[96];
        snprintf(path, sizeof path, "sdmc:/aria-trace-%llu.bin", (unsigned long long)dump.start);
        FILE *fp = fopen(path, "wb");
        if (fp) {
            bool ok = fwrite(&dump, 1, sizeof dump, fp) == sizeof dump;
            if (fclose(fp) == 0 && ok) result = 0;
        }
        fsdevUnmountAll();
    }
    fsExit();
    smExit();
    return result;
}

int main(void) {
    bool started[CORES] = {0};
    memcpy(dump.magic, "ARIAT01", 8);
    dump.frequency = armGetSystemTickFreq();
    dump.period = dump.frequency / HZ;
    dump.start = armGetSystemTick() + 10 * dump.frequency;
    for (unsigned i = 0; i < CORES; ++i) {
        Lane *l = &dump.lanes[i];
        l->core = i;
        l->error = threadCreate(&workers[i], sample, l, NULL, 0x4000, 0x38, i);
        if (R_FAILED(l->error)) continue;
        l->error = svcSetThreadCoreMask(workers[i].handle, i, 1ULL << i);
        if (R_SUCCEEDED(l->error)) {
            Result rc = threadStart(&workers[i]);
            if (R_SUCCEEDED(rc)) {
                started[i] = true;
                continue;
            }
            l->error = rc;
        }
        threadClose(&workers[i]);
    }
    for (unsigned i = 0; i < CORES; ++i) {
        if (!started[i]) continue;
        if (R_FAILED(threadWaitForExit(&workers[i]))) return 4;
        threadClose(&workers[i]);
    }
    return save();
}
#endif
