"""Synthetic metric checks and optional irregular-grid/paired-ring regressions."""

import json
import os
from pathlib import Path
import subprocess
import unittest

import numpy as np

from metrics import compare_holdout, high_band, matched_rows


def holdout(bank, *flags):
    cmd = ["cargo", "run", "--quiet", "--locked", "-p", "kokoro-hrtf", "--example",
           "hrtf_holdout", "--", str(bank.resolve()), *flags]
    lines = subprocess.check_output(cmd, cwd=Path(__file__).resolve().parents[2]).splitlines()
    return [json.loads(line) for line in lines]


class MetricTests(unittest.TestCase):
    def test_high_band_separates_delay_gain_and_silence(self):
        x = np.zeros((1, 2, 32))
        y = np.zeros_like(x)
        x[0, 0, 4] = y[0, 0, 24] = 1.
        errors = high_band(x, y, 48000)
        for summary in errors.values():
            self.assertEqual(summary["excluded"], 1)
            self.assertLess(summary["maximum"], 1e-5)
        errors = high_band(y, x * 0.5, 48000)
        self.assertAlmostEqual(errors["high_lsd_db"]["maximum"], 6.020599913)
        self.assertAlmostEqual(errors["high_aligned_rms_percent"]["maximum"], 50.)

    def test_matched_rows_check_identity_before_comparing(self):
        a = dict(row=9, rate=48000, reference=[[1., 1.]])
        b = dict(a, row=3)
        self.assertEqual(matched_rows([a, b], [b]), [b])
        for bad in [[a, a], [dict(a, row=7)], [dict(a, rate=44100)], [dict(a, reference=[])]]:
            with self.assertRaises(ValueError):
                matched_rows([a, b], bad)


class CipicTests(unittest.TestCase):
    @unittest.skipUnless(os.getenv("KOKORO_CIPIC_DIR"), "local CIPIC 003 banks not supplied")
    def test_scattered_holdout(self):
        for rate in (44100, 48000):
            bank = Path(os.environ["KOKORO_CIPIC_DIR"]) / f"cipic-{rate}.khrtf"
            rows = holdout(bank, "--scattered", "--spherical")
            report = compare_holdout(rows, high=True)
            self.assertEqual((report["held_out"], report["sample_rate"]), (250, rate))
            mode = report["spherical"]
            self.assertEqual(mode["ild_abs_error_db"]["count"], 1000)
            self.assertLessEqual(mode["itd_abs_error_us"]["p95"], 8)
            self.assertLessEqual(mode["ild_abs_error_db"]["p95"], 0.50)
            self.assertLessEqual(mode["ild_abs_error_db"]["maximum"], 3.0)
            self.assertLessEqual(mode["high_aligned_rms_percent"]["p95"], 25.)

    @unittest.skipUnless(os.getenv("KOKORO_CIPIC_DIR"), "local CIPIC 003 banks not supplied")
    def test_all_folds(self):
        self.check_folds(Path(os.environ["KOKORO_CIPIC_DIR"]), "cipic", 0.53, 3.)

    def check_folds(self, directory, prefix, p95, peak):
        for rate in (44100, 48000):
            bank = directory / f"{prefix}-{rate}.khrtf"
            rows = []
            for fold in range(5):
                rows.extend(holdout(bank, f"--scattered={fold}", "--spherical"))
            self.assertEqual(sorted(r["row"] for r in rows), list(range(1250)))
            result = compare_holdout(rows)["spherical"]
            self.assertEqual(result["ild_abs_error_db"]["count"], 5000)
            self.assertLessEqual(result["itd_abs_error_us"]["p95"], 12)
            self.assertLessEqual(result["ild_abs_error_db"]["p95"], p95)
            self.assertLessEqual(result["ild_abs_error_db"]["maximum"], peak)
            if prefix == "cip8":
                boundary = compare_holdout([r for r in rows if r["row"] == 950])["spherical"]
                self.assertLessEqual(boundary["itd_abs_error_us"]["maximum"], 8)
                self.assertLessEqual(boundary["ild_abs_error_db"]["maximum"], 1.6)

    @unittest.skipUnless(os.getenv("KOKORO_CIPIC_008_DIR"), "local CIPIC 008 banks not supplied")
    def test_second_subject(self):
        self.check_folds(Path(os.environ["KOKORO_CIPIC_008_DIR"]), "cip8", 0.80, 4.5)


@unittest.skipUnless(os.getenv("KOKORO_ARI_DIR"), "local ARI banks not supplied")
class RingTests(unittest.TestCase):
    def test_same_targets_across_and_within_interleaved_rings(self):
        for subject in ("nh2", "nh4"):
            for rate in (44100, 48000):
                bank = Path(os.environ["KOKORO_ARI_DIR"]) / f"{subject}-{rate}.khrtf"
                within = holdout(bank, "--within-odd")
                across = matched_rows(holdout(bank, "--elevation"), within)
                self.assertEqual(len(across), 320)
                self.assertEqual(len(within), 320)
                current = compare_holdout(within)["bilinear"]
                self.assertLessEqual(current["itd_abs_error_us"]["p95"], 24)
                ild = current["ild_abs_error_db"]
                self.assertLessEqual(ild["p95"], 2.09 if subject == "nh2" else 1.98)
                self.assertLessEqual(ild["maximum"], 9.7 if subject == "nh2" else 8.45)

    def test_even_ring_group(self):
        for subject in ("nh2", "nh4"):
            for rate in (44100, 48000):
                bank = Path(os.environ["KOKORO_ARI_DIR"]) / f"{subject}-{rate}.khrtf"
                rows = holdout(bank, "--within-even")
                self.assertEqual(len({r["row"] for r in rows}), 374)
                current = compare_holdout(rows)["bilinear"]
                self.assertLessEqual(current["itd_abs_error_us"]["p95"], 26)
                ild = current["ild_abs_error_db"]
                self.assertLessEqual(ild["p95"], 2.02 if subject == "nh2" else 1.93)
                self.assertLessEqual(ild["maximum"], 8.2 if subject == "nh2" else 8.7)
