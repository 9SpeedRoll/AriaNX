"""Turn a Switch pacing_*.json or benchmark_*.json into replay input with real
stream timestamps.

    python scripts/pacing-capture.py pacing_1.json capture.trace

Each run becomes a picture count followed by one line per picture: submitted,
decoded (both microseconds), the 90 kHz RTP timestamp and the frame number.

A manual benchmark has network rows only. Its pictures are taken as submitted
when assembled, and decoded one after another at the recording's mean decode
time.
"""
import json
import sys


def main(source, target):
    with open(source, encoding="utf-8") as file:
        data = json.load(file)
    frame = data["network_columns"].index("frame")
    rtp = data["network_columns"].index("rtp_timestamp")
    with open(target, "w", encoding="ascii", newline="\n") as out:
        if "runs" in data:
            comparison(data, out, frame, rtp)
        else:
            manual(data, out, rtp)


def write(out, name, rows, missing):
    print(f"{name}: {len(rows)} pictures, {missing} left out")
    if len(rows) > 1:
        out.write(f"{len(rows)}\n")
        out.writelines(f"{a} {b} {c} {d}\n" for a, b, c, d in rows)


def manual(data, out, rtp):
    number = data["network_columns"].index("frame")
    assembled = data["network_columns"].index("assembled_us")
    decode = round(data["stats"]["decode_ms"]["mean"] * 1000)
    rows, done = [], 0
    start = data["network_frames"][0][assembled] - 5000
    for row in data["network_frames"]:
        at = row[assembled] - start
        done = max(done, at) + decode
        rows.append((at, done, row[rtp], row[number]))
    write(out, data["profile"].get("codec", "manual"), rows, 0)


def comparison(data, out, frame, rtp):
    number = data["decoded_columns"].index("frame")
    submitted = data["decoded_columns"].index("submitted_us")
    decoded = data["decoded_columns"].index("decoded_us")
    for run in data["runs"]:
        stamps = {row[frame]: row[rtp] for row in run["network_frames"]}
        # A picture without a transport match has no timestamp to replay.
        rows = [
            (row[submitted], row[decoded], stamps[row[number]], row[number])
            for row in run["decoded"]
            if row[number] in stamps and 0 < row[submitted] <= row[decoded]
        ]
        missing = len(run["decoded"]) - len(rows)
        write(out, run["preset"], rows, missing)


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    main(*sys.argv[1:])
