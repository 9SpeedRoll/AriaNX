"""Synthetic camera timing checks. Run with python scripts/test_click_camera_lag.py."""
import csv
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


class ClickCameraTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def run_trial(self, expression, *extra):
        # Three presses at 0.5, 2 and 3.5 s. The audio track starts 250 ms late.
        src = ("color=black:s=320x180:r=120:d=5,"
               "drawbox=30:40:100:100:white:t=fill:enable='between(mod(n,180),62,115)',"
               "drawbox=190:40:100:100:white:t=fill:enable='between(mod(n,180),64,117)'")
        audio = f"aevalsrc=exprs='0.6*({expression}+eq(mod(n,72000),33600))':s=48000:d=4.75"
        subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-f", "lavfi", "-i", src,
                        "-itsoffset", "0.25", "-f", "lavfi", "-i", audio, "-c:v", "mpeg4",
                        "-c:a", "pcm_s16le", "test.mov"], cwd=self.root, check=True)
        script = Path(__file__).resolve().with_name("click-camera-lag.py")
        result = subprocess.run([sys.executable, script, "test.mov", "--host", "80,90",
                                 "--client", "240,90", "--expected", "3", "--csv", "test.csv",
                                 *extra], cwd=self.root, text=True, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        with (self.root/"test.csv").open(newline="") as f:
            rows = list(csv.DictReader(f))
        self.assertEqual(len(rows), 3)
        for r in rows:
            self.assertAlmostEqual(float(r["extra_ms"]), 1000/60, delta=.01)
        return rows, result.stdout

    def test_offset_and_release(self):
        rows, message = self.run_trial("eq(mod(n,72000),12000)", "--video-minus-audio-ms", "5")
        self.assertNotIn("WARNING", message)
        for i, r in enumerate(rows):
            self.assertAlmostEqual(float(r["sound_ms"]), 500+1500*i, delta=.01)
            self.assertAlmostEqual(float(r["sound_host_ms"]), 7.5, delta=.01)
            self.assertAlmostEqual(float(r["sound_client_ms"]), 24.167, delta=.01)

    def test_missing_sound_and_two_possible_onsets(self):
        # No first click. Two plausible sounds near the second. Last one remains valid.
        rows, message = self.run_trial("eq(n,80000)+eq(n,84000)+eq(n,156000)")
        self.assertIn("WARNING", message)
        self.assertEqual([r["sound_ms"] for r in rows[:2]], ["", ""])
        self.assertAlmostEqual(float(rows[2]["sound_ms"]), 3500, delta=.01)

    def test_video_only(self):
        rows, message = self.run_trial("0", "--video-only")
        self.assertNotIn("WARNING", message)
        self.assertTrue(all(r["sound_ms"] == "" for r in rows))


if __name__ == "__main__":
    unittest.main()
