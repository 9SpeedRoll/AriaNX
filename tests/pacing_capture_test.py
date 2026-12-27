"""Exercise the replay converter with network-only and measured recordings."""
from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
import json
from pathlib import Path
import runpy
from tempfile import TemporaryDirectory
import unittest


SCRIPT = Path(__file__).resolve().parents[1] / "scripts/pacing-capture.py"
convert = runpy.run_path(str(SCRIPT))["main"]


class PacingCaptureTest(unittest.TestCase):
    def setUp(self):
        self.report = {
            "profile": {"codec": "HEVC"},
            "stats": {"decode_ms": {"mean": 2.5}},
            "network_columns": ["assembled_us", "frame", "rtp_timestamp"],
            "network_frames": [[900000, 8, 12000], [920000, 9, 13500]],
        }

    def replay(self):
        with TemporaryDirectory() as directory:
            source = Path(directory) / "input.json"
            target = Path(directory) / "output.trace"
            source.write_text(json.dumps(self.report), encoding="utf-8")
            self.output, self.warnings = StringIO(), StringIO()
            with redirect_stdout(self.output), redirect_stderr(self.warnings):
                convert(source, target)
            return target.read_text(encoding="ascii")

    def test_network_only_keeps_legacy_estimate(self):
        self.assertEqual(self.replay(), "2\n5000 7500 12000 8\n25000 27500 13500 9\n")
        self.assertIn("Estimating", self.warnings.getvalue())
        self.report["network_frames"] = []
        self.assertEqual(self.replay(), "")

    def test_manual_joins_owner_times_by_frame_and_flags_recorder_loss(self):
        self.report.update(
            decoded_columns=["decoded_us", "submitted_us", "frame"],
            decoded=[[9100, 8000, 7], [13750, 11250, 8], [32200, 30200, 9], [32000, -1, 9]],
            network_dropped_rows=3,
            decoded_dropped_rows=4,
        )
        self.assertEqual(self.replay(), "2\n11250 13750 12000 8\n30200 32200 13500 9\n")
        self.assertIn("2 left out", self.output.getvalue())
        self.assertIn("3 network and 4 decoded", self.warnings.getvalue())
        self.report["decoded"] = []
        self.assertEqual(self.replay(), "")

    def test_comparison_keeps_reused_frame_ids_separate(self):
        self.report.update(
            decoded_columns=["frame", "submitted_us", "decoded_us"],
            runs=[
                dict(preset=name, network_frames=[[900000, 8, rtp], [920000, 9, rtp + 1500]],
                     decoded=[[8, 11000, 14000], [9, 31000, 34000]])
                for name, rtp in [("Extreme", 12000), ("Low Latency", 30000)]
            ],
        )
        del self.report["network_frames"]
        self.assertEqual(self.replay(), "2\n11000 14000 12000 8\n31000 34000 13500 9\n"
                                        "2\n11000 14000 30000 8\n31000 34000 31500 9\n")
        self.assertFalse(self.warnings.getvalue())


if __name__ == "__main__":
    unittest.main()
