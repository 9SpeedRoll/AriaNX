"""Delay between two screens showing scripts/latency-timer.html in one slow-motion clip.

python scripts/switch-camera-lag.py CLIP --pc X,Y,DX,DY --switch X,Y,DX,DY --pc-track X0,Y0,X1,Y1 --switch-track X0,Y0,X1,Y1

Positions are pixels in frame 60: the centre of square 0, then the spacing
between columns and rows. A track box is a detailed, unchanging area on the same
screen. Needs ffmpeg, ffprobe and numpy. Being one square off changes the result
by 10 ms, so check a few frames by eye.
"""
import argparse
import subprocess
import numpy as np

nums = lambda s: [float(v) for v in s.split(",")]
a = argparse.ArgumentParser()
a.add_argument("clip")
for n in ("pc", "switch", "pc-track", "switch-track"):
    a.add_argument("--" + n, type=nums, required=True)
a = a.parse_args()
probe = lambda e: subprocess.run(["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries", e, "-of", "csv=p=0", a.clip], check=True, capture_output=True, text=True).stdout.split()
w, h = map(int, probe("stream=width,height")[0].strip(",").split(","))
pts = np.array([float(v.strip(",")) for v in probe("frame=pts_time")])
raw = subprocess.run(["ffmpeg", "-v", "error", "-i", a.clip, "-fps_mode", "passthrough", "-pix_fmt", "gray", "-f", "rawvideo", "-"], check=True, capture_output=True).stdout
F = np.frombuffer(raw, np.uint8).reshape(-1, h, w).astype(np.float32)
assert len(F) == len(pts)
BASE = 59


def track(box):
    x0, y0, x1, y1 = map(int, box)
    T = F[BASE][y0:y1, x0:x1]
    T = T - T.mean()
    out = np.zeros((len(F), 2), int)
    for order in (range(BASE, len(F)), range(BASE - 1, -1, -1)):
        dx = dy = 0
        for i in order:
            best = (-2, dx, dy)
            for u in range(dx - 3, dx + 4):
                for v in range(dy - 3, dy + 4):
                    if x0 + u < 0 or y0 + v < 0 or x1 + u > w or y1 + v > h:
                        continue
                    W = F[i][y0 + v:y1 + v, x0 + u:x1 + u]
                    W = W - W.mean()
                    best = max(best, (float((W * T).sum() / np.sqrt((W * W).sum() * (T * T).sum() + 1)), u, v))
            _, dx, dy = best
            out[i] = dx, dy
    return out


def squares(box, grid):
    x, y, dx, dy = grid
    r = max(2, int(dx * .23))
    m = track(box)
    A = np.array([[F[i][int(y + c // 10 * dy) + m[i][1] - r:int(y + c // 10 * dy) + m[i][1] + r + 1,
                        round(x + c % 10 * dx) + m[i][0] - r:round(x + c % 10 * dx) + m[i][0] + r + 1].mean()
                   for c in range(20)] for i in range(len(F))])
    lo, hi = np.percentile(A, [30, 98], axis=0)
    B = np.clip((A - lo) / (hi - lo + 1), 0, 1.2)
    B[:, hi - lo < 25] = 0
    return B


P, S = squares(a.pc_track, a.pc), squares(a.switch_track, a.switch)
# The monitor's own squares give real time. Skip the normal-speed ramps.
phase = np.unwrap(np.angle(P ** 2 @ np.exp(2j * np.pi * (np.arange(20) * 10 + 5) / 200))) * 100 / np.pi
rate = np.array([np.polyfit(pts[max(0, i - 15):i + 16], phase[max(0, i - 15):i + 16], 1)[0] for i in range(len(pts))])
ok = np.where(abs(rate / np.median(rate) - 1) < .08)[0]
r = max(np.split(ok, np.where(np.diff(ok) > 1)[0] + 1), key=len)
t = pts[r] * np.polyfit(pts[r], phase[r], 1)[0]
P, S = P[r], S[r]
use = [c for c in range(20) if P[:, c].std() > .1 and S[:, c].std() > .1]
g, L = np.arange(t[0] + 100, t[-1] - 5, .5), np.arange(-10, 90, .5)


def lag(q):
    s = np.stack([np.interp(q, t, S[:, c]) for c in use])
    s -= s.mean(1, keepdims=True)
    fit = []
    for l in L:
        p = np.stack([np.interp(q - l, t, P[:, c]) for c in use])
        p -= p.mean(1, keepdims=True)
        fit.append((p * s).sum() / np.sqrt((p * p).sum() * (s * s).sum()))
    return float(L[np.argmax(fit)]), float(max(fit))


every = [lag(g[i:i + 400])[0] for i in range(0, len(g) - 400, 400)]
ms, fit = lag(g)
print(f"delay {ms:.1f} ms, fit {fit:.2f}, {len(use)} squares, {(t[-1] - t[0]) / 1000:.1f} s of slow motion")
print(f"each 0.2 s: {min(every)}-{max(every)} ms over {len(every)} windows")
