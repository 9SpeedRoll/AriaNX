"""Read the ARIAT01 little-endian dump without third-party packages."""
import argparse
import csv
import math
import struct
from pathlib import Path

HEADER = struct.Struct("<8sQQQ")
LANE = struct.Struct("<IIII")
ROW = struct.Struct("<QQQ")
ROWS = 1801
SIZE = HEADER.size + 4 * (LANE.size + ROWS * ROW.size)


def decode(data):
    if len(data) != SIZE:
        raise ValueError(f"expected {SIZE} bytes, found {len(data)}")
    magic, frequency, start, period = HEADER.unpack_from(data)
    if magic != b"ARIAT01\0" or not period or period != frequency // 20:
        raise ValueError("bad magic or clock")
    result = []
    off = HEADER.size
    for core in range(4):
        index, count, error, cpu_error = LANE.unpack_from(data, off)
        off += LANE.size
        if index != core or count > ROWS:
            raise ValueError("bad lane")
        rows = []
        prev = None
        for i in range(count):
            tick, idle, cpu = ROW.unpack_from(data, off + i * ROW.size)
            slot, late = divmod(tick - start, period)
            if not 0 <= slot < ROWS or prev and slot <= prev[0]:
                raise ValueError("invalid or repeated sample slot")
            busy = own = None
            if prev:
                _, last, old_idle, old_cpu = prev
                dt = tick - last
                # Never present a discontinuous idle counter as 100% CPU.
                if 0 <= idle - old_idle <= dt:
                    busy = 100 * (dt - idle + old_idle) / dt
                if not cpu_error and 0 <= cpu - old_cpu <= dt:
                    own = 100 * (cpu - old_cpu) / dt
            missed = slot - prev[0] - 1 if prev else slot
            # Include missed periods in wake delay, even for the first observation.
            delay = (late + missed * period) * 1000 / frequency
            rows.append(dict(core=core, tick=tick, elapsed_ms=(tick-start)*1000/frequency,
                             interval_ms=(tick-prev[1])*1000/frequency if prev else None,
                             wake_delay_ms=delay, missed=missed, busy_pct=busy,
                             sampler_pct=own, idle_ticks=idle, sampler_ticks=None if cpu_error else cpu))
            prev = slot, tick, idle, cpu
        off += ROWS * ROW.size
        result.append((error, cpu_error, rows))
    return result


def summarize(rows):
    def weighted(key):
        valid = [r for r in rows if r[key] is not None]
        total = sum(r["interval_ms"] for r in valid)
        if total == 0:
            return "n/a"
        return f'{sum(r[key]*r["interval_ms"] for r in valid)/total:.3f}%'

    delays = sorted(r["wake_delay_ms"] for r in rows)
    timing = "n/a"
    if delays:
        timing = f"{sum(delays)/len(delays):.3f}/{delays[math.ceil(.99*len(delays))-1]:.3f}/{delays[-1]:.3f}"
    invalid = sum(r["busy_pct"] is None for r in rows[1:])
    return (f"busy {weighted('busy_pct')}  sampler {weighted('sampler_pct')}  "
            f"wake mean/p99/max ms {timing}  missing {ROWS-len(rows)}  invalid idle {invalid}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("dump", type=Path)
    parser.add_argument("--csv", type=Path, help="new output file, sorted by tick")
    args = parser.parse_args()
    try:
        with args.dump.open("rb") as fp:
            lanes = decode(fp.read(SIZE + 1))
        all_rows = []
        for core, (error, cpu_error, rows) in enumerate(lanes):
            print(f"core {core}  {summarize(rows)}  lane_rc={error:#x} cpu_rc={cpu_error:#x}")
            all_rows.extend(rows)
        if not all_rows:
            parser.error("no usable samples")
        if args.csv:
            with args.csv.open("x", newline="", encoding="utf-8") as fp:
                writer = csv.DictWriter(fp, fieldnames=list(all_rows[0]))
                writer.writeheader()
                writer.writerows(sorted(all_rows, key=lambda r: r["tick"]))
    except (ValueError, OSError) as exc:
        parser.error(str(exc))


if __name__ == "__main__":
    main()
