"""Test 3 USB. Replay the first chance to replace an old Low Latency picture.

Python 3.10+, standard library. No scheduler, renderer or display simulation.
The horizon replay stops at one attempt, including on timeout.
"""

import argparse
import json
from bisect import bisect_left
from collections import deque
from dataclasses import dataclass
from pathlib import Path
from statistics import mean

DEFAULT = Path("dist/drain-1798305458513/drain_1798305458513.json")
HORIZON = 5_000_000  # owner microseconds
CAPS = range(0, 4001, 250)
# Labels for *scoring* only, from repeats/omissions vs sampled GPU cadence.
# Stop at the first RCAS cutover. Both Extreme arms recover on their own.
SPANS = (((7425, 7429),), ((9842, 9859),), ((12254, 14022),),
         ((14535, 15015), (15618, 16426)))


@dataclass(frozen=True)
class Row:
    frame: int
    select: int
    prev_return: int
    worker: int
    done: int
    following: tuple
    armed: bool
    unguarded: bool

    def eligible(self, cap, age, lag):
        # The decision sees ready / in flight / neither. It never asks how
        # much time remains. The worker hint is assumed observable until
        # owner publication. Test 3 did not record that hint or publication.
        ready = self.done + lag <= self.select
        return self.armed and (ready or (cap > 0 and self.select - self.worker >= age))

    def residual(self, lag):
        return max(0, self.done + lag - self.select)


def table(columns, rows):
    return [dict(zip(columns, row, strict=True)) for row in rows]


def measured(data, run):
    frames = table(data["presented_columns"], run["presented"])
    decoded = table(data["decoded_columns"], run["decoded"])
    for q in decoded:
        if q["depth_before_push"] > 0:
            print("queued pair at successor", q["frame"], "done us", q["decoded_us"])
    for i, (a, b) in enumerate(zip(frames, frames[1:])):
        if b["frame"] == a["frame"] + 1:
            continue
        times = [p["presented_us"] for p in frames[i:i + 5]]
        print("omission before", b["frame"], "selected after decode us",
              b["selected_us"] - b["decoded_us"], "fresh return gaps us",
              [y - x for x, y in zip(times, times[1:])])


def trace(data, run):
    """Produce detector state from *prior* retirements, independent of labels."""
    drain = run["drain"]
    assert drain["version"] == 3 and not drain["gpu_dropped"]
    frames = table(data["presented_columns"], run["presented"])
    graphics = table(data["graphics_columns"], run["graphics"])
    decoded = table(data["decoded_columns"], run["decoded"])
    gpu = table(drain["gpu_columns"], drain["gpu"])
    d = {q["frame"]: q for q in decoded}
    p = {q["frame"]: q for q in frames}
    g = {q["frame"]: q for q in gpu if q["kind"] == 1}
    assert len(d) == len(decoded) and len(p) == len(frames)
    assert all(not q["dropped"] for q in gpu)
    assert all(b["frame"] == a["frame"] + 1 for a, b in zip(decoded, decoded[1:]))
    pairs = deque(sorted((q["calibration_end_tick"],
                          q["calibration_start_tick"] - q["calibration_gpu_tick"] / 32)
                         for q in gpu if q["calibration_gpu_tick"]))
    samples = deque(sorted((q["fence_end_tick"], q["frame"],
                            q["gpu_start_tick"] / 32 - q["submit_start_tick"])
                           for q in gpu if q["kind"] == 1 and q["gpu_start_tick"]))
    last = deque(maxlen=3)
    calibration = None
    reset_at = -1
    for i, (current, gfx) in enumerate(zip(frames, graphics, strict=True)):
        if not gfx["rcas"]:
            break
        fid = current["frame"]
        if i == 0:
            continue
        prev = frames[i - 1]
        # At the following pump, the owner can pop records that retired by
        # the previous native return. Do not use the current frame's fence.
        cutoff = g[prev["frame"]]["present_end_tick"]
        while pairs and pairs[0][0] <= cutoff:
            calibration = pairs.popleft()
        while samples and samples[0][0] <= cutoff:
            _, past, delta = samples.popleft()
            if calibration and cutoff - calibration[0] <= 1_100_000 * 19.2:
                # Lower clock-bracket endpoint, 19.2 CPU and 614.4 GPU ticks/us.
                # Ignore positive time from selection to native submission.
                age = p[past]["selected_us"] - p[past]["assembled_us"]
                last.append((past, age + (delta + calibration[1]) / 19.2))
            else:
                last.clear()
        if fid != prev["frame"] + 1:
            reset_at = fid  # do not reuse evidence across a known omission
        high = len(last) == 3 and min(t for _, t in last) >= 20_000
        armed = high and last[0][0] >= reset_at
        following = tuple(d[k + 1]["decoded_us"] - d[k]["decoded_us"]
                          for k in range(fid + 1, fid + 4))
        yield Row(fid, current["selected_us"], prev["presented_us"],
                  d[fid + 1]["worker_start_us"], d[fid + 1]["decoded_us"],
                  following, armed, high)


def sliding(rows, cap, age, lag):
    # Re-start a hypothetical one-shot rule at every armed selection for
    # which the episode has another 5 s. Retain prior detector history.
    candidates = [x for x in rows if x.eligible(cap, age, lag)]
    times = [x.select for x in candidates]
    behind = []
    holds = []
    successes = timeouts = large = 0
    for x in rows:
        end = x.select + HORIZON
        if end > rows[-1].select:
            break
        if not x.armed:
            continue
        behind.append(HORIZON)
        j = bisect_left(times, x.select)
        if j == len(times) or times[j] >= end:
            continue
        attempt = candidates[j]
        remaining = attempt.residual(lag)
        holds.append(min(remaining, cap, end - attempt.select))
        if attempt.select + min(remaining, cap) > end:
            continue
        if remaining > cap:
            timeouts += 1
            continue
        successes += 1
        behind[-1] = attempt.select + remaining - x.select
        large += max(attempt.following) > 25_000
    n = len(behind)
    # 'large' counts windows, not unique gaps or observed presentation hitches.
    return (n, successes, timeouts, n - successes - timeouts, mean(behind) / 50_000,
            mean(holds) / 1000 if holds else None, large)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("capture", type=Path, nargs="?", default=DEFAULT)
    args = parser.parse_args()
    data = json.loads(args.capture.read_bytes())
    episodes = []
    for i, (run, spans) in enumerate(zip(data["runs"], SPANS, strict=True)):
        measured(data, run)
        rows = list(trace(data, run))
        early = [x for x in rows if not any(a <= x.frame <= b for a, b in spans)]
        print(run["preset"], run["drain"]["arm"], "early rows", len(early),
              "false armed IDs before reset", [x.frame for x in early if x.unguarded],
              "after reset", [x.frame for x in early if x.armed])
        for a, b in spans:
            late = [x for x in rows if a <= x.frame <= b]
            # First recorded selection lacks previous return and prior evidence.
            assert late[-1].frame == b and late[0].frame in (a, a + 1)
            print("episode", a, b, "armed", sum(x.armed for x in late))
            if i < 2:
                continue
            onset = (run["presented"][0][4] if a == run["presented"][0][0]
                     else (run["drain"]["restore"] or run["drain"]["refill"])["presented_us"])
            episodes.append(late)
            print("first armed", next(x.frame for x in late if x.armed))
            print("counts after gating by cap in us, zero publication lag")
            print({cap: sum(x.eligible(cap, 0, 0) and x.residual(0) <= cap
                            for x in late) for cap in CAPS})
            print("first eligible, not first success, per (cap, min worker age) us")
            for cap, age in [(0, 0), (2000, 1500), (2500, 1000), (2750, 750),
                             (3000, 500), (3500, 250), (3750, 0)]:
                x = next((x for x in late if x.eligible(cap, age, 100)), None)
                if x:
                    print(cap, age, x, "wait us at lag 100", x.residual(100),
                          "since marker us", x.select - onset,
                          "prev return to D1 us", x.done - x.prev_return)
                else:
                    print(cap, age, "no attempt")
            print("armed worker starts preceding large decode gaps",
                  [(x.frame, x.following) for x in late
                   if x.eligible(3750, 0, 100) and max(x.following) > 25_000])
    print("episode,lag_us,cap_us,min_worker_age_us,n,success,timeout,other,"
          "behind_pct,mean_hold_ms,windows_next3_decode_gap_gt25")
    for lag in (100, 250, 500):
        for cap in CAPS:
            ages = {0, max(3500 - cap, 0) if cap else 0}
            if cap >= 3500:
                ages.add(250)
            for age in sorted(ages):
                for number, rows in enumerate(episodes, start=1):
                    n, win, timeout, other, pct, hold, large = sliding(rows, cap, age, lag)
                    print(number, lag, cap, age, n, win, timeout, other, round(pct, 2),
                          "-" if hold is None else round(hold, 3), large, sep=",")


if __name__ == "__main__":
    main()
