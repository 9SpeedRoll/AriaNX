"""Extract relative timing only from a Switch four-preset gameplay comparison."""
import argparse
import json
from pathlib import Path


def extract(path):
    data = json.loads(path.read_bytes())
    runs = data["runs"]
    if [r["preset"] for r in runs] != ["Extreme", "Low Latency", "Balanced", "Smooth"]:
        raise ValueError("Expected a complete four-preset comparison")
    for run in runs:
        f = run["fresh"]
        d, p = run["decoded"], run["presented"]
        if run["report"]["profile"]["fps"] != 60 or f["menu_frames"] or len(p) < 2 or not d:
            raise ValueError("Expected 60 FPS gameplay with the overlay closed")
        if any(b[0] <= a[0] or b[4] < a[4] for a, b in zip(d, d[1:])):
            raise ValueError("Out-of-order decoder samples")
        # The first two timing fields use a different clock. Stay on owner time.
        previous = d[0][3]
        yield " ".join(map(str, [run["preset"].replace(" ", ""), len(d), len(p),
            run["report"]["stats"]["cadence"]["scheduler_skips"], f["gaps_over_25ms"],
            *(round(f[k], 4) for k in ("fps", "pipeline_ms_mean", "pipeline_ms_p99",
                                        "gap_ms_mean", "gap_ms_p99"))]))
        for _, _, _, submitted, decoded, _, *_ in d:
            if not previous <= submitted <= decoded:
                raise ValueError("Invalid decoder timestamps")
            yield f"{submitted - previous} {decoded - submitted}"
            previous = submitted
        # Test 13 appends GPU preparation and recovery telemetry.
        for _, _, _, selected, presented, acquire, _, _, menu, *_ in p:
            if menu or presented < selected or acquire < 0:
                raise ValueError("Invalid display sample")
            yield f"{acquire} {presented - selected}"


def selection(path):
    """Reconstruct Balanced selection slots without retaining absolute frame IDs."""
    run = json.loads(path.read_bytes())["runs"][2]
    if run["preset"] != "Balanced" or run["report"]["profile"]["fps"] != 60:
        raise ValueError("Expected Balanced at 60 FPS")
    decoded, presented = run["decoded"], run["presented"]
    origin = min(decoded[0][3], presented[0][1]) - 1
    rows = {x[0]: x[3:5] for x in decoded}
    for frame in presented:
        rows.setdefault(frame[0], frame[1:3])
    ids = {key: i for i, key in enumerate(sorted(rows))}
    yield str(len(rows))
    for key in ids:
        submitted, done = rows[key]
        yield f"{submitted - origin} {done - origin}"
    for frame in presented:
        yield f"{ids[frame[0]]} {frame[3] - origin} {frame[4] - origin}"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("comparison", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--selection", action="store_true",
                        help="Export Balanced selection opportunities instead of service times")
    args = parser.parse_args()
    export = selection if args.selection else extract
    args.output.write_bytes(("\n".join(export(args.comparison)) + "\n").encode("ascii"))
