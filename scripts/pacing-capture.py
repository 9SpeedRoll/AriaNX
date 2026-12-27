"""Turn a Switch pacing_*.json or benchmark_*.json into replay input with real
stream timestamps.

    python scripts/pacing-capture.py pacing_1.json capture.trace

Each run becomes a picture count followed by one line per picture: submitted,
decoded (both microseconds), the 90 kHz RTP timestamp and the frame number.

Both recording modes join measured submission and decode times to RTP by
frame number. Only older, network-only manual benchmarks estimate submission
at assembly and serialize pictures at the recording's mean decode time.
"""
from collections import Counter
import json
import sys


def main(source, target):
    with open(source, encoding="utf-8") as file:
        data = json.load(file)
    frame = data["network_columns"].index("frame")
    rtp = data["network_columns"].index("rtp_timestamp")
    with open(target, "w", encoding="ascii", newline="\n") as out:
        for run in data.get("runs", [data]):
            network_lost = run.get("network_dropped_rows", 0)
            decoded_lost = run.get("decoded_dropped_rows", 0)
            if network_lost or decoded_lost:
                print(f"Partial replay. Recorder dropped {network_lost} network and "
                      f"{decoded_lost} decoded rows.", file=sys.stderr)
            if "runs" not in data and "decoded" not in data:
                legacy_manual(data, out, rtp)
            else:
                measured(data, run, out, frame, rtp)


def write(out, name, rows, missing):
    print(f"{name}: {len(rows)} pictures, {missing} left out")
    if len(rows) > 1:
        out.write(f"{len(rows)}\n")
        out.writelines(f"{a} {b} {c} {d}\n" for a, b, c, d in rows)


def legacy_manual(data, out, rtp):
    number = data["network_columns"].index("frame")
    assembled = data["network_columns"].index("assembled_us")
    decode = round(data["stats"]["decode_ms"]["mean"] * 1000)
    rows, done = [], 0
    if not data["network_frames"]:
        return write(out, "manual", rows, 0)
    print("Network-only benchmark. Estimating handoff and decode times.", file=sys.stderr)
    start = data["network_frames"][0][assembled] - 5000
    for row in data["network_frames"]:
        at = row[assembled] - start
        done = max(done, at) + decode
        rows.append((at, done, row[rtp], row[number]))
    write(out, data["profile"].get("codec", "manual"), rows, 0)


def measured(data, run, out, frame, rtp):
    number = data["decoded_columns"].index("frame")
    submitted = data["decoded_columns"].index("submitted_us")
    decoded = data["decoded_columns"].index("decoded_us")
    ids = Counter(row[frame] for row in run["network_frames"])
    stamps = {row[frame]: row[rtp] for row in run["network_frames"]
              if row[frame] >= 0 and ids[row[frame]] == 1}
    # A picture without a transport match has no timestamp to replay.
    rows = [
        (row[submitted], row[decoded], stamps[row[number]], row[number])
        for row in run["decoded"]
        if row[number] in stamps and 0 < row[submitted] <= row[decoded]
    ]
    missing = len(run["decoded"]) - len(rows)
    write(out, run.get("preset", "manual"), rows, missing)


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    main(*sys.argv[1:])
