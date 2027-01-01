"""Static, packaged and end-to-end checks for offline KEMAR calibration."""

import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import numpy as np

from evaluate_kemar import evaluate, treble_errors
from kemar_calibration import equalize, levels, power, read_reference, supports, treble_envelope
from refine_kemar import EXAMPLES, midpoints, original, package, refine, sample


def points(angles):
    angles = np.deg2rad(angles)
    return np.column_stack([np.zeros_like(angles), np.sin(angles), -np.cos(angles)])


class Calibration(unittest.TestCase):
    def test_source_must_match_before_parsing(self):
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp) / "subject_165.sofa"
            source.write_bytes(b"unrelated reference")
            out = Path(tmp) / "bundle"
            with self.assertRaisesRegex(ValueError, "SHA-256"):
                package(source, out)
            self.assertFalse(out.exists())
            out.mkdir()
            with self.assertRaisesRegex(ValueError, "already exists"):
                package(source, out)

    def test_spatial_support_for_an_isolated_gap(self):
        grid = points([-40, -30, -20, -10, 10, 20, 30, 40, 50])
        queries = points([-25, 0, 25])
        selections = list(supports(grid, queries))
        self.assertEqual(len(selections), 2)
        for keep, use in selections:
            if use[1]:
                np.testing.assert_array_equal(use, [False, True, False])
                np.testing.assert_array_equal(np.flatnonzero(keep), [0, 1, 3, 4, 6, 8])
            else:
                self.assertTrue(keep.all())

    def test_midpoints_use_only_retained_geometry(self):
        _, _, grid, ir = original(44100)
        self.assertEqual(midpoints(grid).shape, (725, 3))
        np.testing.assert_allclose(np.linalg.norm(midpoints(grid), axis=1), 1, atol=2e-7)
        with patch("refine_kemar.correction") as correct:
            out = refine(None, grid, ir, grid[:4], ir[:4], 44100)
            correct.assert_not_called()
            np.testing.assert_array_equal(out, ir[:4])
            with self.assertRaisesRegex(ValueError, "outside"):
                refine(None, grid, ir, points([-60]), ir[:1], 44100)

    def test_treble_envelope_respects_ear_order_power_and_band_limits(self):
        grid = points([-20, 0, 20])
        query = points([-10, 10])
        measured = np.zeros((3, 2, 256))
        measured[..., 45] = 1.
        baseline = measured[:2].copy()
        baseline[:, 0, 45] = .1
        baseline[:, 1, 45] = 10.
        for rate in (44100, 48000):
            db = treble_envelope(grid, measured, query, baseline, rate)
            freq = np.fft.rfftfreq(1024, 1/rate)
            band = (freq >= 4000) & (freq < 16000)
            np.testing.assert_array_equal(db[..., (freq <= 3500) | (freq >= 17800)], 0.)
            self.assertTrue((db[:, 0, band] > 0).all())
            self.assertTrue((db[:, 1, band] < 0).all())
            self.assertLessEqual(np.abs(db).max(), 16/3)
            power_ratio = (10**(db[..., band]/10)).mean(-1)
            self.assertLessEqual(10*np.log10(power_ratio.max()), .5 + 1e-10)
            flipped = treble_envelope(grid, measured[:, ::-1], query, baseline[:, ::-1], rate)
            np.testing.assert_allclose(db, flipped[:, ::-1], atol=1e-10)
            flat = treble_envelope(grid, measured, query, measured[:2], rate)
            np.testing.assert_allclose(flat, 0., atol=1e-10)

    def test_treble_metrics_score_both_ears_and_keep_extra_ild_separate(self):
        truth = np.zeros((3, 2, 256))
        truth[..., 8] = 1.
        prediction = truth.copy()
        prediction[1, 1] *= .5
        metrics = treble_errors(truth, prediction, 48000)
        for m in metrics["lsd_by_band_db"].values():
            self.assertEqual((m["count"], m["excluded"], m["worst_row"], m["worst_ear"]),
                             (6, 0, 1, "right"))
            self.assertAlmostEqual(m["maximum"], 20*np.log10(2.))
        extra = metrics["ild_8000_16000_abs_error_db"]
        self.assertEqual(extra["count"], 3)
        self.assertAlmostEqual(extra["maximum"], 20*np.log10(2.))

    def test_reciprocal_equalizer_preserves_arrival_and_ear_order(self):
        for rate in (44100, 48000):
            impulse = np.zeros((2, 2, 256))
            impulse[:, 0, 110] = 1.
            impulse[:, 1, 123] = 1.
            delta = np.array([[.8, -.8, .8], [-.8, .8, -.8]])
            out = equalize(impulse, rate, delta)
            np.testing.assert_array_equal(out.argmax(-1), [[110, 123], [110, 123]])
            np.testing.assert_allclose(levels(power(out.astype(float), rate)), delta, atol=.1)


@unittest.skipUnless(os.getenv("KOKORO_CIPIC_165"), "set KOKORO_CIPIC_165 to subject_165.sofa")
class CalibratedMeasurements(unittest.TestCase):
    def test_grid_and_whole_ring_holdouts(self):
        reference = read_reference(Path(os.environ["KOKORO_CIPIC_165"]))
        for rate in (44100, 48000):
            for split, count in [("horizontal", 354), ("elevation", 333),
                                 ("elevation-even", 320), ("single", 653)]:
                with self.subTest(rate=rate, split=split):
                    report = evaluate(reference, rate, split)
                    self.assertEqual(report["count"], count)
                    mode = report["calibrated"]
                    itd, ild = mode["itd_abs_error_us"], mode["ild_abs_error_db"]
                    self.assertEqual((itd["count"], ild["count"]), (count, 4*count))
                    self.assertLessEqual(itd["p95"], 20)
                    self.assertLessEqual(itd["maximum"], 32)
                    self.assertLessEqual(ild["p95"], 1.)
                    if split == "horizontal":
                        self.assertLessEqual(ild["p95"], .72)
                        self.assertLessEqual(ild["maximum"], 3.)
                    else:
                        self.assertLessEqual(ild["maximum"], 3.9 if split == "elevation" else 6.)
                        high = mode["ild_abs_error_by_band_db"]["4000-8000"]
                        self.assertLess(high["p95"], 2.)
                        self.assertLess(ild["p95"], report["baseline"]["ild_abs_error_db"]["p95"])
                        for band, metric in mode["lsd_by_band_db"].items():
                            self.assertEqual((metric["count"], metric["excluded"]), (count*2, 0))
                            raw = report["baseline"]["lsd_by_band_db"][band]
                            self.assertLess(metric["p95"], raw["p95"])
                            self.assertLess(metric["maximum"], raw["maximum"])
                        self.assertLess(mode["high_lsd_db"]["p95"], 6.3)
                        self.assertLess(mode["high_aligned_rms_percent"]["maximum"], 100.)
                    if split == "elevation":
                        self.assertLess(abs(mode["350"]["4000-8000"]["error"]), 1.6)
                        for band in mode["353"].values():
                            self.assertLess(abs(band["error"]), 1.)

    def test_full_bundle_preserves_originals_and_credits(self):
        with tempfile.TemporaryDirectory() as tmp:
            bundle = Path(tmp) / "delivery"
            package(Path(os.environ["KOKORO_CIPIC_165"]), bundle)
            notice = (bundle / "THIRD_PARTY_NOTICES.txt").read_text(encoding="utf-8")
            for text in ("MIT Media Laboratory", "Regents of the University of California",
                         "1 Shields Avenue", "subject_165.sofa"):
                self.assertIn(text, notice)
            for rate in (44100, 48000):
                _, _, grid, ir = original(rate)
                path = bundle / f"kemar-refined-{rate}.khrtf"
                for bilinear in (False, True):
                    np.testing.assert_array_equal(sample(path, grid, bilinear), ir)
                log = subprocess.check_output([EXAMPLES / "check_hrtf", path, "--bilinear"], text=True)
                self.assertEqual(log.splitlines()[-1],
                                 "1435 directions, 256 taps, max absolute error 0")
