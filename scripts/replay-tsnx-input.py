"""Measure built-in Tailscale input latency while captured video arrives.

Run python scripts/replay-tsnx-input.py [path/to/benchmark.json] after preparing
the live Tailscale crate. Without a benchmark the video is a steady 60 fps.
Two real engines exchange encrypted UDP on this machine. The worker's idle wait
follows the Switch's 1 ms poll. CPU, socket and scheduler costs are the desktop's.
"""
import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile


def write_trace(capture, seconds, output):
    columns = capture["network_columns"]
    stamp = columns.index("rtp_timestamp")
    count = columns.index("data_packets")
    frames = capture["network_frames"]
    # Skip stream startup. Keep the capture's own frame sizes and gaps.
    frames = frames[min(120, len(frames) // 4):]
    if not frames:
        raise SystemExit("no assembled video frames")
    ticks, previous = 0, frames[0][stamp]
    for row in frames:
        ticks += (row[stamp] - previous) % (1 << 32)
        previous = row[stamp]
        if ticks > seconds * 90000:
            break
        print(ticks, row[count], file=output)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("benchmark", type=Path, nargs="?")
    parser.add_argument("--seconds", type=float, default=3)
    parser.add_argument("--slow-sockets", action="store_true",
                        help="charge each read the cost captured on a busy Switch")
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[1]
    env = dict(os.environ)
    env.pop("ARIA_RTP_TRACE", None)
    env.pop("ARIA_SLOW_SOCKETS", None)
    if args.slow_sockets:
        env["ARIA_SLOW_SOCKETS"] = "1"
    with tempfile.TemporaryDirectory() as directory:
        if args.benchmark:
            trace = Path(directory) / "trace.txt"
            with trace.open("w", encoding="ascii", newline="\n") as output:
                write_trace(json.loads(args.benchmark.read_text(encoding="utf-8")),
                            args.seconds, output)
            env["ARIA_RTP_TRACE"] = str(trace)
        subprocess.run(
            ["cargo", "test", "--release", "--locked", "--offline", "--features", "live",
             "--lib", "input_latency_replay", "--", "--ignored", "--nocapture"],
            cwd=root / "rust/switch/tailscale", env=env, check=True)


if __name__ == "__main__":
    main()
