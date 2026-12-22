"""Replay the longest fully busy, loss-free direct UDP run in a Switch capture.

Run with python scripts/replay-tsnx-scheduler.py path/to/benchmark.json --stress
Both stream_diag.log files are read next to the benchmark. The optional
--native test uses the desktop UDP loopback and needs cached Cargo dependencies.
"""
import argparse
import json
import math
import re
import statistics
import os
import subprocess
import tempfile
from pathlib import Path


def sample(text, name):
    return int(re.search(rf"\b{name}=(\d+)", text)[1])


def load(path, *, ipc=False):
    benchmark = json.loads(path.read_text(encoding="utf-8"))
    if benchmark["network_dropped_rows"]:
        raise ValueError("frame capture truncated")
    frames = benchmark["network_frames"]
    index = {f[0]: f for f in frames}
    times = []
    directory = path.parent
    logs = [directory / name for name in ("stream_diag.log.1", "stream_diag.log")]
    lines = [line for log in logs if log.exists()
             for line in log.read_text(errors="replace").splitlines()]
    start = max(i for i, line in enumerate(lines) if "Stream connected" in line)
    probes = {}
    stages = {}
    for line in lines[start:]:
        m = re.search(r"\bt=([\d.]+)s", line)
        if not m:
            continue
        t = float(m[1])
        if "tick t=" in line:
            match = re.search(r"rxFrame=(\d+)~(\d+)us", line)
            if match and int(match[1]) in index:
                times.append(int(match[2]) - index[int(match[1])][5])
        if "probe t=" in line and " | Direct | " in line:
            match = re.search(r"RTP loss session .*?\((\d+)/(\d+)\)", line)
            if match:
                probes[t] = int(match[1])
        if "Built-in UDP" in line and "stageCallsTotalMaxUs" in line:
            stages[t] = line
    offset = statistics.median(times)
    if len(times) < 5 or statistics.median(abs(x - offset) for x in times) > 2000:
        raise ValueError("cannot align frame and log clocks")
    prev = None
    runs = []
    for t, line in sorted(stages.items()):
        current = [sample(line, k) for k in ("interval", "outerFull", "outerPackets")]
        if prev:
            a, older = prev
            steps, full, packets = [v - u for u, v in zip(older, current)]
            costs = {k: tuple(map(int, v.split(","))) for k, v in re.findall(
                r"(control|recv|ingest|relay|flush|wait)=([\d,]+)", line)}
            if (steps == 1 and 0.9 < t - a < 1.2 and t in probes and a in probes
                    and probes[t] == probes[a] and full == costs["relay"][0] > 0
                    and packets == full * 48 and costs["recv"][0] == 3 * full):
                if not runs or runs[-1][-1][1] != a:
                    runs.append([])
                runs[-1].append((a, t, full, costs))
        prev = t, current
    def clock(frame):
        return (frame[5] + offset) / 1e6
    segments = [[x for x in run if clock(frames[0]) <= x[0] and x[1] <= clock(frames[-1])]
                for run in runs]
    intervals = max(segments, key=len, default=[])
    if len(intervals) < 2:
        raise ValueError("no sustained fully busy segment with zero RTP gaps")
    first, last = intervals[0][0], intervals[-1][1]
    clip = [f for f in frames if first < clock(f) <= last]
    if any(y[0] != x[0] + 1 for x, y in zip(clip, clip[1:])):
        raise ValueError("nonconsecutive frame IDs in segment")
    if ipc:
        socket_budget(stages, probes, frames, clock, intervals)
    return intervals, clip


def socket_budget(stages, probes, frames, clock, intervals):
    """Account for Test 17's default 3 TCP + 6 UDP route. No per-poll timer exists."""
    first, last = intervals[0][0], intervals[-1][1]
    def change(k):
        return sample(stages[last], k) - sample(stages[first], k)
    turns = sum(i[2] for i in intervals)
    calls = sum(i[3]["recv"][0] for i in intervals)
    print(f"outer calls={calls}, positive batches={change('batches')}, "
          f"outer packets={change('outerPackets')}, video queued={change('videoQueued')}, "
          f"batched loopback sends={change('sendBatches')}, sent in batches={change('sendBatched')}")
    if calls == change("batches") and change("batched") == calls * 16:
        # libnx _mmsgInitCommon: count byte, sockaddr_in, iovec and header fields.
        size = math.ceil((1 + 16*(2040 + 16 + 28))/4096)*4096
        print(f"libnx recv scratch: {size} bytes/call, {calls*size/2**20:.2f} MiB cumulative")
    print(f"default first listener polls: {9*turns} individual vs {turns} grouped "
          "(excludes extra ports, follow-up reads, streams and poll failures)")
    # Use only adjacent frames inside one complete sample window. Never
    # attribute a gap crossing a window boundary to either stage.
    rows = []
    for a, b in zip(sorted(stages), sorted(stages)[1:]):
        if not (clock(frames[0]) <= a < b <= clock(frames[-1])
                and a in probes and b in probes and 0.9 < b-a < 1.2
                and sample(stages[b], "interval") == sample(stages[a], "interval")+1):
            continue
        costs = {k: tuple(map(int, v.split(","))) for k, v in re.findall(
            r"(control|recv|relay)=([\d,]+)", stages[b])}
        if len(costs) != 3 or not all(x[0] for x in costs.values()):
            continue
        clip = [f for f in frames if a < clock(f) <= b]
        if len(clip) < 2 or probes[b] != probes[a] or clip[-1][0]-clip[0][0] != len(clip)-1:
            continue
        full = sample(stages[b], "outerFull") - sample(stages[a], "outerFull")
        busy = full / costs["relay"][0]
        if not 0 <= busy <= 1:
            continue
        rows.append((busy, costs, clip))
    for label, lo, hi in [("light", 0, .25), ("mixed", .25, 1), ("full", 1, 1.01)]:
        subset = [(c, f) for busy, c, f in rows if lo <= busy < hi]
        if not subset:
            continue
        gaps = sorted(g for _, fs in subset for g in delta([f[5]/1000 for f in fs]))
        source = sorted(g for _, fs in subset for g in delta([f[1]/90 for f in fs]))
        print(f"{label}: {len(subset)} windows, {len(gaps)} frame gaps mean/p99 ms "
              f"{statistics.mean(gaps):.2f}/{gaps[math.ceil(.99*len(gaps))-1]:.2f}, "
              f"RTP mean/p99 {statistics.mean(source):.2f}/{source[math.ceil(.99*len(source))-1]:.2f}")
        for stage in ("recv", "relay", "control"):
            vals = [cost[stage] for cost, _ in subset]
            mean = sum(v[1] for v in vals)/sum(v[0] for v in vals)
            print(f"  {stage} mean/max ms {mean/1000:.3f}/{max(v[2] for v in vals)/1000:.3f}, "
                  f"windows with call >16.67ms {sum(v[2]>16667 for v in vals)}")
    # Restrict this comparison to fully busy windows where the source
    # emitted a regular stream. Stage maxima have no individual timestamps.
    for recv, relay in [(False, False), (True, False), (False, True), (True, True)]:
        group = [fs for busy, c, fs in rows if busy == 1
                 and (c["recv"][2] > 16667) == recv and (c["relay"][2] > 16667) == relay
                 and max(delta([f[1]/90 for f in fs])) < 20]
        gaps = sorted(g for fs in group for g in delta([f[5]/1000 for f in fs]))
        if gaps:
            print(f"full, over budget recv={recv} relay={relay}: {len(group)} windows, "
                  f"gap mean/p99 {statistics.mean(gaps):.2f}/{gaps[math.ceil(.99*len(gaps))-1]:.2f} ms, "
                  f">33.3 ms {sum(g>100/3 for g in gaps)}/{len(gaps)}")


def delta(values):
    return [b - a for a, b in zip(values, values[1:])]


def metrics(stamps):
    gaps = sorted(delta(stamps))
    return [statistics.mean(gaps), gaps[math.ceil(len(gaps)*0.99)-1],
            sum(t < 5 for t in gaps), sum(t > 100/3 for t in gaps),
            statistics.mean(abs(t - 1000/60) for t in gaps)]


def model(intervals, frames, release, phase=0, fixed=1.0, stall=0):
    # Saturated service clock. Preserve measured per-turn costs, without
    # assuming that the same packets will arrive again on the next run.
    finish = []
    now = 0
    turn = 0
    for _, _, turns, costs in intervals:
        receive = (costs["recv"][1] + costs["ingest"][1]) / (3000 * turns)
        relay = costs["relay"][1] / (1000 * turns)
        overhead = sum(costs[k][1] for k in ("control", "flush", "wait")) / (1000 * turns)
        for _ in range(turns):
            turn += 1
            if stall and turn % 40 == 0:
                now += stall
            for _ in range(3):
                now += receive + relay * (1 - fixed) / 3
                finish.append(now)
            now += overhead + relay * fixed
    # FEC and non-video interleaving are unknown. Scale cumulative data
    # counts to all observed outer packets and sweep batch alignment.
    scale = len(finish) * 16 / sum(f[6] for f in frames)
    cumulative = 0
    stamps = []
    for f in frames:
        cumulative += f[6]
        slot = math.ceil((cumulative * scale + phase) / release) * (release // 16)
        stamps.append(finish[min(len(finish), slot) - 1])
    return stamps


def stress(intervals, frames, *, worker_scale=1.0, tail_ms=22, report=True, traces=None,
           load_scale=None, poll_saving=0.0, selection=None, waits=None):
    """What-if tests. Same received datagrams and service costs for both policies.

    Derive load from the loss-free segment. Extra outer traffic is anonymous
    padding. Lost data is assumed unrepaired. No decoder or IDR prediction.
    """
    turns = sum(x[2] for x in intervals)
    total = 48 * turns
    scale = total / sum(f[6] for f in frames) if load_scale is None else load_scale
    # Charge one observed mean receive+ingest per full batch, one overhead
    # per turn. Interpolate short calls to a 0.35 ms minimum. The fixed share
    # of the other work is unknown, so vary it in the separate phase sweep.
    receive = sum(c["recv"][1] + c["ingest"][1] for _, _, _, c in intervals) / (turns*3000)
    other = sum(c[k][1] for _, _, _, c in intervals
                for k in ("control", "relay", "flush", "wait")) / (turns*1000)
    source = [(x[1] - frames[0][1])/90 for x in frames]
    if selection is not None:
        cases = selection
    elif not report:
        cases = ["20ms clusters", "reordered tails"]
    else:
        cases = ["paced", "sparse", "20ms clusters", "80ms pause", "300ms pause",
                 "reordered tails", "loss bursts", "worker stalls"]
        print(f"service: {receive:.3f} ms/full batch, {other:.3f} ms/turn outside receive+ingest")
        print("model                incomplete   mean  p99 -> mean  p99   abs error -> new   max input wait")
    outcomes = {}
    for case in cases:
        arrivals = []
        missing = set()
        for i, frame in enumerate(frames):
            count = frame[6]
            start = source[i]
            if case == "sparse":
                count = 1
            size = round(count * scale)
            for k in range(size):
                at = start + 10*k/size
                data = i if k < count else None
                if case == "20ms clusters":
                    at = math.ceil(at/20)*20
                if case in ("80ms pause", "300ms pause"):
                    pause = 80 if case == "80ms pause" else 300
                    if 500 <= at % 1000 < 500 + pause:
                        at = at - at % 1000 + 500 + pause
                if case == "reordered tails" and i % 5 == 0 and k == count - 1:
                    at += tail_ms
                if case == "loss bursts" and 500 <= at % 1000 < 512:
                    if data is not None:
                        missing.add(i)
                    continue
                arrivals.append((at, data))
        arrivals.sort(key=lambda pair: pair[0])
        old, new = [0.0]*len(frames), [0.0]*len(frames)
        pos = 0
        now = 0
        turn = 0
        worst_wait = 0
        while pos < len(arrivals):
            turn += 1
            now = max(now, arrivals[pos][0])
            if case == "worker stalls" and turn % 40 == 0:
                now += 20
            begin = pos
            for _ in range(3):
                end = pos
                while end < len(arrivals) and end-pos < 16 and arrivals[end][0] <= now:
                    end += 1
                n = end-pos
                if not n:
                    break
                worst_wait = max(worst_wait, now - arrivals[pos][0])
                now += 0.35 + (receive-0.35)*n/16
                for _, idx in arrivals[pos:end]:
                    if idx is not None:
                        new[idx] = now
                pos = end
                if n < 16:
                    break
            for _, idx in arrivals[begin:pos]:
                if idx is not None:
                    old[idx] = now
            overhead = 0.5 + (other-0.5)*(pos-begin)/48
            now += worker_scale * (overhead - poll_saving)
        # A later frame cannot pass a still-pending earlier frame.
        def ordered(values):
            high = 0
            for i, v in enumerate(values):
                if i not in missing:
                    assert v > 0
                    high = max(high, v)
                    yield high
        a, b = list(ordered(old)), list(ordered(new))
        assert len(a) == len(b) == len(frames)-len(missing)
        assert all(y <= x for x, y in zip(a, b))
        if traces is not None:
            traces[case.replace(" ", "_")] = (a, b)
        a, b = metrics(a), metrics(b)
        outcomes[case] = (a, b)
        if waits is not None:
            waits[case] = worst_wait
        if report:
            print(f"{case:20} {len(missing):6}  {a[0]:5.2f} {a[1]:5.2f} -> {b[0]:5.2f} {b[1]:5.2f}  "
              f"{a[4]:6.2f} -> {b[4]:5.2f}   {worst_wait:7.2f} ms")
    return outcomes


def sensitivity(intervals, frames):
    # Probe the two cases where an earlier previous frame may increase
    # the next inter-frame gap. No claim that listener polling saves this much.
    for scale in (0.8, 1.0, 1.2):
        for delay in (10, 22, 40):
            outcomes = stress(intervals, frames, worker_scale=scale, tail_ms=delay, report=False)
            old, new = outcomes["reordered tails"]
            print(f"turn overhead x{scale}, tail +{delay}ms: p99 {old[1]:.2f} -> {new[1]:.2f}, "
                  f"mean abs error {old[4]:.2f} -> {new[4]:.2f}")
        old, new = outcomes["20ms clusters"]
        print(f"turn overhead x{scale}, clustered: p99 {old[1]:.2f} -> {new[1]:.2f}")


def export_owner(path, capture, intervals, frames, *, ipc=False):
    """Write paired decoder-input timestamps in us for the real playback owner."""
    data = json.loads(capture.read_text(encoding="utf-8"))
    if data["profile"]["fps"] != 60:
        raise ValueError("owner replay requires a 60 Hz capture")
    source = data["network_frames"]
    actual = [(f[5] - source[0][5]) / 1000 for f in source]
    decode = round(data["stats"]["decode_ms"]["mean"] * 1000)
    render = round(data["stats"]["render_ms"]["mean"] * 1000)
    traces = {"recorded": (actual, actual)}
    for phase in range(48):
        traces[f"full_{phase}"] = (model(intervals, frames, 48, phase),
                                   model(intervals, frames, 16, phase))
    stress(intervals, frames, report=True, traces=traces)
    # Keep the calibrated service costs and packet expansion. Vary only
    # the frame sizes and RTP spacing using a disjoint part of the capture.
    from itertools import groupby
    used = {f[0] for f in frames}
    remaining = (f for f in source if f[0] not in used)
    runs = groupby(enumerate(remaining), key=lambda row: row[1][0] - row[0])
    held = max(([f for _, f in run] for _, run in runs), key=len, default=[])
    if len(held) >= 60:
        print("held out:", len(held), "frames,", (held[-1][1]-held[0][1])/90000, "seconds")
        scale = 48 * sum(x[2] for x in intervals) / sum(f[6] for f in frames)
        separate = {}
        stress(intervals, held, load_scale=scale, traces=separate)
        traces.update({"held_" + name: pair for name, pair in separate.items()})
        if ipc:
            # Compare against the SAME 16-packet publication policy. A faster
            # poll may change the batch boundaries, so compare gaps, not lead.
            # Stay below the assumed 500 us fixed cost even on empty turns.
            for us in (0, 12.5, 25, 50):
                waits = {}
                timed = {}
                outcomes = stress(intervals, held, report=False, load_scale=scale,
                                  selection=["paced", "20ms clusters", "worker stalls", "loss bursts"],
                                  waits=waits, poll_saving=8*us/1000, traces=timed)
                # Use the same pair format as held_* so the second column
                # measures the 16-packet policy at each independent cost.
                traces.update({f"poll{int(8*us)}_" + k: v for k, v in timed.items()})
                for name, (_, m) in outcomes.items():
                    print(f"net poll saving {8*us} us/turn {name}: mean/p99 {m[0]:.2f}/{m[1]:.2f} ms "
                          f"peak packet wait {waits[name]:.2f} ms")
        # Sensitivity only. There is no measured Horizon poll saving yet.
        for factor in (0.8, 1.2):
            print("held out, overhead factor", factor)
            variant = {}
            stress(intervals, held, load_scale=scale, worker_scale=factor, traces=variant)
            traces.update({f"cost{int(100*factor)}_" + name: pair
                           for name, pair in variant.items()})
    with path.open("w", encoding="ascii") as out:
        for case, (old, new) in traces.items():
            print(case, len(old), decode, render, file=out)
            for a, b in zip(old, new):
                print(round(a*1000), round(b*1000), file=out)


def native(intervals, frames, *, queue=False):
    # Replay the same 48-datagram turns on the desktop UDP receiver. Use
    # absolute deadlines so sleep rounding does not compound across turns.
    count = sum(x[2] for x in intervals) * 48
    ends = set()
    total = sum(f[6] for f in frames)
    data = 0
    for f in frames:
        data += f[6]
        ends.add(math.ceil(data * count / total))
    assert len(ends) == len(frames)
    with tempfile.TemporaryDirectory() as folder:
        trace = Path(folder) / "turns.txt"
        with trace.open("w", encoding="ascii") as out:
            slot = 0
            for _, _, turns, costs in intervals:
                batch = round((costs["recv"][1] + costs["ingest"][1]) / (turns * 3))
                turn = round(sum(v[1] for v in costs.values()) / turns)
                for _ in range(turns):
                    mask = sum(1 << i for i in range(48) if slot + i + 1 in ends)
                    print(batch, turn, mask, file=out)
                    slot += 48
        root = Path(__file__).resolve().parents[1]
        target = ["--release", "--lib", "queue_contention_replay"] if queue else ["direct_schedule_replay"]
        subprocess.run(["cargo", "test", "--offline", "--locked", "--features", "live",
                        *target, "--", "--ignored", "--nocapture"],
                       cwd=root / "rust/switch/tailscale", check=True,
                       env=dict(os.environ, ARIA_DIRECT_TRACE=str(trace)))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("capture", type=Path)
    parser.add_argument("--owner-trace", type=Path, help="write a playback owner test fixture")
    parser.add_argument("--stress", action="store_true", help="model pauses, reordering, bursts and loss")
    parser.add_argument("--native", action="store_true", help="also run a desktop loopback replay")
    parser.add_argument("--queue", action="store_true", help="time the video queue on two desktop threads")
    parser.add_argument("--ipc", action="store_true", help="report socket counts and stage timing by load")
    args = parser.parse_args()
    try:
        intervals, frames = load(args.capture, ipc=args.ipc)
    except (ValueError, OSError, statistics.StatisticsError) as exc:
        parser.error(str(exc))
    print(intervals[0][0], intervals[-1][1], "frames", len(frames), "turns", sum(x[2] for x in intervals))
    print("metric: mean_ms p99_ms under5ms over33ms mean_abs_error_ms")
    print("observed", metrics([f[5]/1000 for f in frames]))
    # Sensitivity to whether relay wall time is per turn or spread over packets.
    for fixed in [1., .5, 0.]:
        for n in [48, 16]:
            trials = [metrics(model(intervals, frames, n, phase, fixed)) for phase in range(48)]
            print(f"fixed={fixed} release={n}", [round(statistics.mean(v), 2) for v in zip(*trials)])
    for n in (48, 16):
        print("20ms stall every 40 turns, release", n, metrics(model(intervals, frames, n, stall=20)))
    if args.owner_trace:
        export_owner(args.owner_trace, args.capture, intervals, frames, ipc=args.ipc)
    if args.stress:
        if not args.owner_trace:
            stress(intervals, frames)
        sensitivity(intervals, frames)
    if args.native:
        native(intervals, frames)
    if args.queue:
        native(intervals, frames, queue=True)
