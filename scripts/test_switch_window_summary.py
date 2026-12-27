"""python -I scripts/test_switch_window_summary.py"""
import io
import runpy
import unittest
from contextlib import redirect_stdout
from pathlib import Path


summary = runpy.run_path(str(Path(__file__).with_name("switch-window-summary.py")))
GPU = ("kind frame submit_start_tick present_end_tick gpu_start_tick gpu_end_tick "
       "calibration_start_tick calibration_gpu_tick calibration_end_tick").split()
FRAME = [7, 1000, 2000, 3000, 5000]
# Native submission to present return takes 1 ms. GPU starts at +2 ms,
# then runs for 1 ms. The CPU and GPU epochs are intentionally different.
SAMPLE = [1, 7, 192000, 211200, 1228900, 1843300, 191999, 100, 192001]
UNCALIBRATED = SAMPLE[:-3] + [0, 0, 0]


def mode(preset, first_p, first_g, renderer):
    return dict(preset=preset, first_presented=first_p, first_gpu=first_g,
                display=dict(renderer_id=renderer, buffer_count=3, swap_interval=0))


def report(**doc):
    with redirect_stdout(io.StringIO()) as output:
        summary["report"](doc)
    return output.getvalue()


class WindowTests(unittest.TestCase):
    def test_manual_uses_column_names_and_anchors_gpu_to_return(self):
        columns = "assembled_us decoded_us selected_us presented_us frame".split()
        text = report(preset="Extreme", presented_columns=columns, gpu_columns=GPU,
                      presented=[FRAME[1:] + FRAME[:1]], gpu=[SAMPLE])
        self.assertIn("Extreme n=1", text)
        self.assertIn("P iv n/a", text)
        self.assertIn("submit>GPU 2.00", text)
        self.assertIn("D>GPU est 4.00", text)
        self.assertIn("samples=1 | gpu work 1.00", text)

    def test_compare_and_legacy_diagnostic_calibration_stays_in_run(self):
        runs = [dict(preset=p, presented=[FRAME], gpu=[UNCALIBRATED])
                for p in ("Extreme", "Low Latency", "Balanced", "Smooth")]
        runs[0]["gpu"] = [SAMPLE]
        text = report(gpu_columns=GPU, runs=runs)
        self.assertEqual(text.count("samples=1"), 1)
        self.assertEqual(text.count("samples=0"), 3)
        drain = dict(arm="stock", gpu_columns=GPU, gpu=[SAMPLE])
        text = report(runs=[dict(preset="Extreme", presented=[FRAME], drain=drain)])
        self.assertIn("Extreme stock", text)
        self.assertIn("samples=1", text)

    def test_renderer_reset_isolates_repeated_ids_and_clocks(self):
        modes = [mode("Smooth", 0, 0, 1), mode("Balanced", 1, 1, 2)]
        text = report(presentation_modes=modes, gpu_columns=GPU,
                      presented=[FRAME, FRAME], gpu=[SAMPLE, UNCALIBRATED])
        before, after = text.split("Balanced")
        self.assertIn("Smooth | buffers=3 interval=0", before)
        self.assertIn("samples=1", before)
        self.assertIn("samples=0 | gpu work 1.00", after)

    def test_delayed_retirement_across_preset_change_joins_by_frame(self):
        modes = [mode("Extreme", 0, 0, 1), mode("Smooth", 1, 0, 1)]
        text = report(presentation_modes=modes, gpu_columns=GPU,
                      presented=[FRAME, [8, 11000, 12000, 13000, 15000]],
                      gpu=[SAMPLE, [2] + SAMPLE[1:]])
        before, after = text.split("Smooth")
        self.assertIn("samples=1", before)
        self.assertIn("samples=0", after)

    def test_missing_and_ambiguous_data(self):
        self.assertIn("no per-frame", report(network_frames=[[7]]))
        self.assertIn("H>P n/a", report(presented=[[-1] + FRAME[1:]]))
        for extra in [dict(gpu=[SAMPLE, SAMPLE]), dict(gpu=[SAMPLE], mode_dropped_rows=1)]:
            self.assertIn("samples=0", report(presented=[FRAME], gpu_columns=GPU, **extra))

    def test_impossible_clock_alignment_keeps_independent_duration(self):
        # A fence cannot have retired before the GPU even starts executing.
        text = report(presented=[FRAME], gpu_columns=GPU + ["fence_end_tick"],
                      gpu=[SAMPLE + [215000]])
        self.assertIn("samples=0 | gpu work 1.00", text)


if __name__ == "__main__":
    unittest.main()
