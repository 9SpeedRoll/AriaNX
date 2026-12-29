"""Estimate acoustic mouse-down to light from one original, real-time A/V recording.

python scripts/click-camera-lag.py clip.mov --client 960,330 --host 320,330 --csv trial.csv
Coordinates are centres in the upright video. Keep the camera still. Hold each
press for half a second. Leave a second between presses. Check each pairing.
Requires FFmpeg and NumPy. Timing uses the file's original presentation clock.
"""
import argparse
import csv
import math
import re
import subprocess
from pathlib import Path

import numpy as np


def point(value):
    try:
        x, y = map(int, value.split(","))
        if x >= 8 and y >= 8:
            return x, y
    except ValueError:
        pass
    raise argparse.ArgumentTypeError("Use X,Y at least 8 pixels inside the picture")


def decode(clip, *args, log="error"):
    p = subprocess.run(["ffmpeg", "-nostdin", "-hide_banner", "-v", log, "-copyts",
                        "-i", str(clip), *args], capture_output=True)
    info = p.stderr.decode(errors="replace")
    if p.returncode:
        raise ValueError(info[-700:])
    return p.stdout, info


def rises(t, brightness):
    if len(t) < 5 or np.any(np.diff(t) <= 0):
        raise ValueError("Missing or non-increasing frame times")
    lo, hi = np.percentile(brightness, [1, 99])
    if hi - lo < 35:
        raise ValueError("Low patch contrast. Check the centre coordinates and exposure.")
    # Require two dark frames before arming and two bright frames to confirm.
    # Timestamp the first bright frame and retain the preceding dark bound.
    bright = brightness >= (lo + hi) / 2
    edges = np.flatnonzero(~bright[:-3] & ~bright[1:-2] & bright[2:-1] & bright[3:]) + 2
    return [(t[i-1], t[i]) for i in edges]


def screen(clip, centre):
    x, y = centre
    # Crop after FFmpeg applies the phone's rotation. Keep only patch means.
    vf = (f"crop=16:16:{x-8}:{y-8}:exact=1,signalstats,"
          "metadata=mode=print:key=lavfi.signalstats.YAVG:file=-")
    raw, _ = decode(clip, "-map", "0:v:0", "-vf", vf, "-fps_mode", "passthrough",
                    "-f", "null", "-")
    times = np.array(re.findall(rb"pts_time:\s*(\S+)", raw), float) * 1000
    values = np.array(re.findall(rb"YAVG=(\S+)", raw), float)
    if len(times) != len(values):
        raise ValueError("Could not match video timestamps to brightness")
    return rises(times, values), float(np.median(np.diff(times)))


def sounds(clip, threshold):
    # ashowinfo timestamps and output data refer to the same decoded samples.
    raw, log = decode(clip, "-map", "0:a:0", "-af",
                      "aformat=sample_fmts=flt:channel_layouts=mono,ashowinfo",
                      "-f", "f32le", "-", log="info")
    frames = re.findall(r"pts_time:(\S+).*?\brate:(\d+) nb_samples:(\d+)", log)
    samples = np.frombuffer(raw, "<f4")
    if not frames or len(samples) != sum(int(f[2]) for f in frames):
        raise ValueError("Audio sample count disagrees with timestamps. Try --video-only.")
    times, rates, sizes = np.asarray(frames, float).T
    if np.any(rates != rates[0]) or np.any(np.diff(times) <= 0):
        raise ValueError("Audio timestamps or sample rate changed")
    starts = np.cumsum(sizes, dtype=np.int64) - sizes.astype(np.int64)
    # The first large high-frequency change approximates the mechanical onset.
    change = np.abs(np.diff(samples, prepend=np.float32(0)))
    if threshold is None:
        block = max(1, round(rates[0] / 1000))
        if len(change) < block:
            raise ValueError("Audio track is too short")
        peaks = change[:len(change)//block*block].reshape(-1, block).max(axis=1)
        threshold = max(.001, 7 * np.median(peaks))
    idx = np.flatnonzero(change >= threshold)
    if not len(idx):
        return [], threshold
    f = np.searchsorted(starts, idx, side="right") - 1
    hits = times[f] * 1000 + (idx - starts[f]) * 1000 / rates[f]
    # One transient can ring for several milliseconds.
    return hits[np.r_[True, np.diff(hits) > 35]].tolist(), threshold


def unique_pairs(targets, candidates, before, after):
    """Local, one-to-one matches. A missed event must not move later pairs."""
    options = [[j for j, c in enumerate(candidates) if -after <= t-c <= before]
               for t in targets]
    counts = np.bincount([j for row in options for j in row], minlength=len(candidates))
    return [row[0] if len(row) == 1 and counts[row[0]] == 1 else None for row in options]


def describe(label, values):
    if not values:
        print(f"{label}  no unambiguous matches")
        return
    v = sorted(values)
    p99 = f", p99 {v[math.ceil(.99*len(v))-1]:.1f}" if len(v) >= 100 else ""
    print(f"{label}  n={len(v)}, median {np.median(v):.1f}, mean {np.mean(v):.1f}"
          f"{p99}, max {v[-1]:.1f} ms")


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("clip", type=Path)
    p.add_argument("--client", type=point, required=True, help="streamed patch centre X,Y")
    p.add_argument("--host", type=point, help="local host patch centre X,Y")
    p.add_argument("--expected", type=int, help="number of physical presses")
    p.add_argument("--video-only", action="store_true", help="compare two screens without audio")
    p.add_argument("--video-minus-audio-ms", type=float,
                   help="median visible tap contact time minus sound onset for calibration taps")
    p.add_argument("--threshold", type=float, help="audio change threshold in full-scale units")
    p.add_argument("--csv", type=Path, help="write frame brackets and separate audio onsets")
    a = p.parse_args()
    if a.video_only and not a.host:
        p.error("--video-only requires --host and --client")
    if a.threshold is not None and not 0 < a.threshold <= 2:
        p.error("--threshold must be positive and at most 2")
    if a.csv and (a.csv.suffix.lower() != ".csv" or a.csv.resolve() == a.clip.resolve()):
        p.error("Choose a separate .csv output")
    client, step = screen(a.clip, a.client)
    host = screen(a.clip, a.host)[0] if a.host else []
    print(f"Camera interval {step:.2f} ms on the file timeline. Check the filmed clock for slow motion.")
    print(f"Detected {len(client)} client presses" + (f" and {len(host)} host presses" if a.host else ""))
    if a.expected is not None and (len(client) != a.expected or (a.host and len(host) != a.expected)):
        print(f"WARNING  Expected {a.expected} presses. Check the filmed counters for omissions.")
    if not client:
        raise ValueError("No stable black-to-white transitions")
    offset = a.video_minus_audio_ms or 0.
    audio = []
    if not a.video_only:
        audio, level = sounds(a.clip, a.threshold)
        print(f"Audio threshold {level:.5g}, {len(audio)} possible sounds including releases")
        if a.video_minus_audio_ms is None:
            print("Uncalibrated. The camera's A/V offset is included in sound-to-light estimates.")
    # Report the midpoint of the observation interval. The CSV retains both bounds.
    mids = [(l+r)/2 for l, r in client]
    hmid = [(l+r)/2 for l, r in host]
    hp = unique_pairs(mids, hmid, 220, 100)
    ap = unique_pairs(mids, [t+offset for t in audio], 250, step)
    totals, local, extra, rows = [], [], [], []
    for n, ((lo, hi), t, h, k) in enumerate(zip(client, mids, hp, ap), 1):
        ok = hi-lo <= step * 1.6
        h_ok = h is not None and host[h][1]-host[h][0] <= step * 1.6
        valid = ok and k is not None
        if valid:
            totals.append(t - audio[k] - offset)
        if h_ok and ok:
            extra.append(t - hmid[h])
        if h_ok and valid:
            local.append(hmid[h] - audio[k] - offset)
        rows.append([n, lo, hi, *(host[h] if h is not None else ("", "")),
                     audio[k] if k is not None else "", totals[-1] if valid else "",
                     local[-1] if h_ok and valid else "", extra[-1] if h_ok and ok else ""])
    if not a.video_only:
        describe("Sound to client", totals)
        if a.host:
            describe("Sound to host", local)
    if a.host:
        describe("Client minus host light", extra)
    if a.csv:
        with a.csv.open("w", newline="") as f:
            w = csv.writer(f)
            w.writerow(["rise", "client_dark_ms", "client_bright_ms", "host_dark_ms",
                        "host_bright_ms", "sound_ms", "sound_client_ms", "sound_host_ms", "extra_ms"])
            w.writerows(rows)
        if not a.video_only:
            with a.csv.with_suffix(".sounds.csv").open("w", newline="") as f:
                w = csv.writer(f)
                w.writerow(["candidate_ms"])
                w.writerows([t] for t in audio)
    if ((not a.video_only and len(totals) != len(client)) or
            (a.host and (len(extra) != len(client) or len(extra) != len(host)))):
        print("WARNING  Some rises lack a unique match or span a frame gap. Review the video and CSV.")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError) as e:
        raise SystemExit(str(e))
