// Rubylight v1, client/protocol/core/src/fec_report.rs (v8.1.6).
// 0x5502 describes individual damaged blocks. Statistical FEC also needs
// clean blocks in a periodic 0x5539 report, independent of HUD sampling.
#pragma once

typedef struct {
    uint32_t data, parity, missing, lost;
} FecTotals;

enum { FEC_PENDING = 4 };
// Video owns writer, the ping thread owns reader. Publish cumulative
// snapshots so a slow reader never loses blocks or stalls the video thread.
static struct {
    bool enabled;
    FecTotals slots[3], total, previous;
    unsigned writer, reader;
    _Atomic unsigned middle;
    uint32_t frame, data, parity;
    unsigned nextBlock, blocks;
    uint64_t since;
    uint32_t seq;
    bool started, received;
} fec;

// Before the video and ping threads start.
static void fecBegin(bool enabled) {
    memset(&fec, 0, sizeof(fec));
    atomic_store(&fec.middle, 1);
    fec.reader = 2;
    fec.enabled = enabled;
}

static void fecSkipped(unsigned count, unsigned data, unsigned parity) {
    fec.total.data += count * data;
    fec.total.parity += count * parity;
    fec.total.missing += count * (data + parity);
    fec.total.lost += count;
}

void ArtemisFecBlock(uint32_t frame, unsigned block, unsigned last, unsigned data,
                     unsigned parity, unsigned arrived, unsigned holes, bool complete) {
    if (!fec.enabled || !data || block > last || last > 3 || arrived > data + parity) return;
    // The host can skip a whole frame. Infer only missing blocks within
    // known layouts, never the tail discarded locally after a failed block.
    if (fec.blocks && frame - fec.frame <= 31) {
        if (frame != fec.frame) {
            fecSkipped(fec.blocks - fec.nextBlock, fec.data, fec.parity);
            fecSkipped(block, data, parity);
        } else if (block > fec.nextBlock) {
            fecSkipped(block - fec.nextBlock, data, parity);
        }
    }
    fec.frame = frame;
    fec.blocks = last + 1;
    fec.nextBlock = complete ? block + 1 : fec.blocks;
    fec.data = data;
    fec.parity = parity;
    // A complete block ends at the highest observed shard. Later parity
    // may still be in flight and is neither received nor lost.
    unsigned missing = data + parity - arrived;
    if (complete && holes < missing) missing = holes;
    unsigned seen = arrived + missing;
    fec.total.data += seen < data ? seen : data;
    fec.total.parity += seen > data ? seen - data : 0;
    fec.total.missing += missing;
    fec.total.lost += !complete;
    if (!fec.started) {
        // Only the ping thread touches since after the first exchange.
        fec.since = PltGetMillis();
        fec.started = true;
    }
    fec.slots[fec.writer] = fec.total;
    fec.writer = atomic_exchange(&fec.middle, fec.writer | FEC_PENDING) & ~FEC_PENDING;
}

// The queue rejects the entire frame on a block gap, before ariaBlock can
// observe it. Use the arriving block's layout to estimate the missing prefix.
// Mark each gap as unrecovered so the next frame won't count the discarded tail.
void ArtemisFecGap(uint32_t frame, unsigned expected, unsigned block, unsigned last,
                   uint32_t fecInfo) {
    if (!fec.enabled || block > last || last > 3) return;
    unsigned data = fecInfo >> 22;
    unsigned parity = (data * ((fecInfo >> 4) & 0xff) + 99) / 100;
    for (; expected < block; ++expected)
        ArtemisFecBlock(frame, expected, last, data, parity, 0, 0, false);
}

static void fecFlush(void) {
    if (!fec.enabled) return;
    if (atomic_load(&fec.middle) & FEC_PENDING) {
        fec.reader = atomic_exchange(&fec.middle, fec.reader) & ~FEC_PENDING;
        fec.received = true;
    }
    if (!fec.received) return;
    FecTotals total = fec.slots[fec.reader];
    uint32_t lost = total.lost - fec.previous.lost;
    uint64_t now = PltGetMillis(), elapsed = now - fec.since;
    if (elapsed < (lost ? 250u : 1000u)) return;
    if (elapsed <= 5000 && lost <= UINT16_MAX) {
        uint8_t bytes[24] = {1};
        phasePut32(bytes + 4, fec.seq++);
        phasePut32(bytes + 8, total.data - fec.previous.data);
        phasePut32(bytes + 12, total.parity - fec.previous.parity);
        phasePut32(bytes + 16, total.missing - fec.previous.missing);
        phasePut32(bytes + 20, lost | ((uint32_t)elapsed << 16));
        (void)sendMessageEnet(0x5539, sizeof(bytes), bytes, CTRL_CHANNEL_GENERIC, 0, true);
    }
    fec.previous = total;
    fec.since = now;
}
