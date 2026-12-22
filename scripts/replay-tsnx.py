"""Replay an AriaNX benchmark's assembled frame counts through the Rust UDP relay.

Run python scripts/replay-tsnx.py path/to/benchmark.json after preparing the
live Tailscale crate. The simulation uses Test 13 busy-period timing assumptions.
Missing frames, parity packets and original packet arrival times are unknown.
"""
import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("benchmark", type=Path)
    args = parser.parse_args()
    capture = json.loads(args.benchmark.read_text(encoding="utf-8"))
    columns = capture["network_columns"]
    stamp = columns.index("rtp_timestamp")
    count = columns.index("data_packets")
    frames = capture["network_frames"]
    if not frames:
        parser.error("no assembled video frames")
    if capture.get("network_dropped_rows"):
        print("Warning: capture omitted some frame rows", flush=True)
    root = Path(__file__).resolve().parents[1]
    with tempfile.TemporaryDirectory() as directory:
        trace = Path(directory) / "trace.txt"
        previous = frames[0][stamp]
        ticks = 0
        with trace.open("w", encoding="ascii") as output:
            for row in frames:
                delta = (row[stamp] - previous) % (1 << 32)
                if delta >= 1 << 31 or not 0 < row[count] <= 65535:
                    parser.error("out-of-order frame or invalid packet count")
                ticks += delta
                previous = row[stamp]
                print(ticks, row[count], file=output)
        print("Modeled mean/p99 in us. saved = assumed us saved per avoided send.",
              flush=True)
        subprocess.run(
            ["cargo", "test", "--locked", "--offline", "--features", "live",
             "udp_trace_replay", "--", "--ignored", "--nocapture"],
            cwd=root / "rust/switch/tailscale",
            env=dict(os.environ, ARIA_RTP_TRACE=str(trace)),
            check=True,
        )


if __name__ == "__main__":
    main()
