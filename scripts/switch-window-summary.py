"""Summarize manual, comparison and diagnostic Switch JSON recordings.

python -I scripts/switch-window-summary.py <recording.json> [...]
"""
import json
import statistics as st
import sys
from collections import Counter, defaultdict
from itertools import groupby, pairwise


def quantile(values, p):
    if not values:
        return "n/a"
    values = sorted(values)
    i, fraction = divmod(p * (len(values) - 1), 1)
    a, b = values[int(i)], values[min(int(i) + 1, len(values) - 1)]
    return f"{a + (b - a) * fraction:.2f}"


def metric(values):
    if not values:
        return "n/a"
    return f"{st.mean(values):.2f}/{st.median(values):.2f}/{quantile(values, .99)}"


def gpu_samples(rows, columns, frames):
    """Join only unambiguous fresh submissions in a single renderer lifetime."""
    gpu = [dict(zip(columns, row)) for row in rows] if columns else []
    clocks = []
    for g in gpu:
        lo, ref, hi = (g.get(f"calibration_{k}_tick", 0) for k in ("start", "gpu", "end"))
        if lo > 0 and ref > 0 and 0 <= hi - lo <= 7680:
            clocks.append(((lo + hi) / 2, ref, (hi - lo) / 38400 + .001))

    fresh = [g for g in gpu if g.get("kind") == 1 and g.get("frame", -1) >= 0]
    counts = Counter(g["frame"] for g in fresh)
    samples = {}
    for g in fresh:
        frame = g["frame"]
        start, end = g.get("gpu_start_tick", 0), g.get("gpu_end_tick", 0)
        if counts[frame] != 1 or frames[frame] != 1 or not 0 < start < end:
            continue
        # GPU duration needs no CPU clock alignment. Use the nearest good
        # calibration for the other metrics, even if it arrived on a redraw.
        work = (end - start) / 614400
        samples[frame] = (work, None, None)
        submit, returned = g.get("submit_start_tick", 0), g.get("present_end_tick", 0)
        if not clocks or not 0 < submit <= returned:
            continue
        cpu, ref, uncertainty = min(clocks, key=lambda c: abs(c[0] - submit))
        if abs(cpu - submit) > 2 * 19_200_000:
            continue
        delay = (cpu - submit) / 19200 + (start - ref) / 614400
        fence = g.get("fence_end_tick")
        if delay < -uncertainty or (fence and delay + work > (fence - submit) / 19200 + uncertainty):
            continue
        # The playback clock is sampled just after Present returns. Align
        # to that point, retaining any small CPU bookkeeping delay in D>GPU.
        samples[frame] = (work, delay, delay - (returned - submit) / 19200)
    return samples


def windows(doc, run):
    columns = doc.get("presented_columns") or []
    fields = "frame assembled_us decoded_us selected_us presented_us".split()
    if columns and not set(fields).issubset(columns):
        print("Missing presentation timing columns")
        return
    indices = [columns.index(k) for k in fields] if columns else range(5)
    if any(len(row) <= max(indices) for row in run["presented"]):
        print("Incomplete presentation timing rows")
        return
    presented = [tuple(row[i] for i in indices) for row in run["presented"]]
    source = run.get("drain") or run
    gpu = source.get("gpu") or []
    gpu_columns = source.get("gpu_columns") or doc.get("gpu_columns")
    modes = run.get("presentation_modes") or [{"first_presented": 0, "first_gpu": 0}]
    if run.get("mode_dropped_rows"):
        # An unrecorded renderer change makes GPU joins unsafe.
        modes = [{"first_presented": 0, "first_gpu": 0, "preset": "Unknown (lost modes)"}]
        gpu = []
    stop = {"first_presented": len(presented), "first_gpu": len(gpu)}
    bounds = pairwise([*modes, stop])

    # A delayed retirement can cross a pacing change. It cannot cross a
    # renderer restart, where frame IDs and calibration must be isolated.
    for _, group in groupby(bounds, lambda pair: (pair[0].get("display") or {}).get("renderer_id")):
        spans = list(group)
        first, last = spans[0][0], spans[-1][1]
        ids = Counter(p[0] for p in presented[first["first_presented"]:last["first_presented"]])
        samples = gpu_samples(gpu[first["first_gpu"]:last["first_gpu"]], gpu_columns, ids)
        for mode, following in spans:
            frames = presented[mode["first_presented"]:following["first_presented"]]
            if not frames:
                continue
            label = mode.get("preset", run.get("preset", "Manual"))
            if source.get("arm"):
                label += " " + source["arm"]
            display = mode.get("display", doc) or {}
            if display.get("buffer_count"):
                label += f" | buffers={display['buffer_count']} interval={display.get('swap_interval', '?')}"
                if display.get("swap_interval_source") == "default":
                    label += " (default)"
            if display.get("operation_mode"):
                label += " " + display["operation_mode"]
            yield label, frames, samples


def summarize(label, frames, samples):
    gaps = [(b[4] - a[4]) / 1000 for a, b in pairwise(frames)]
    skipped = sum(b[0] != a[0] + 1 for a, b in pairwise(frames) if min(a[0], b[0]) >= 0)
    hp, hd, ds, submit, dg, work = [], [], [], [], [], []
    bins = defaultdict(list)
    for frame, handoff, decoded, selected, presented in frames:
        ds.append((selected - decoded) / 1000)
        if frame < 0:  # Unmatched decoder output has no measured handoff.
            continue
        hp.append((presented - handoff) / 1000)
        hd.append((decoded - handoff) / 1000)
        if frame in samples:
            duration, delay, offset = samples[frame]
            work.append(duration)
            if delay is not None:
                submit.append(delay)
                dg.append((presented - decoded) / 1000 + offset)
                bins[(presented - frames[0][4]) // 5_000_000].append(dg[-1])
    trend = [round(st.median(bins[k]), 2) if k in bins else None
             for k in range(max(bins, default=-1) + 1)]
    print(f"{label} n={len(frames)} idgaps={skipped} hitch>25={[round(v, 1) for v in gaps if v > 25]}")
    print(f"   H>P {metric(hp)} | H>D {metric(hd)} | D>S {metric(ds)} | P iv {metric(gaps)}")
    print(f"   submit>GPU {metric(submit)} | D>GPU est {metric(dg)} p01={quantile(dg, .01)}"
          f" samples={len(dg)} | gpu work {metric(work)}")
    print(f"   D>GPU est by 5s {trend}")


def report(doc):
    print(doc.get("version", "Unknown version"), "ms mean/median/p99, P is CPU return after Present")
    for run in doc.get("runs", [doc]):
        dropped = {k: v for k, v in run.items() if k.endswith("_dropped_rows") and v}
        if dropped:
            print("Incomplete capture", dropped)
        if not run.get("presented"):
            print(run.get("preset", "Manual"), "no per-frame presentations")
            continue
        for window in windows(doc, run):
            summarize(*window)


if __name__ == "__main__":
    for path in sys.argv[1:]:
        with open(path, "rb") as recording:
            report(json.load(recording))
