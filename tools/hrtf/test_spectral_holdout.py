"""Synthetic spectral checks and optional ARI transfer regression."""

import os
from pathlib import Path
import unittest

import numpy as np

from spectral_holdout import compare, magnitude_targets, minimum_phase


class SpectralHoldout(unittest.TestCase):
    def test_minimum_phase_recovers_causal_filter_without_delay(self):
        impulse = np.array([0., 0., 1., -0.4, 0.1])
        spectrum = np.fft.rfft(impulse, n=512)
        rebuilt = minimum_phase(np.abs(spectrum))
        np.testing.assert_allclose(np.fft.irfft(rebuilt)[:3], impulse[2:], atol=1e-10)
        np.testing.assert_allclose(np.abs(rebuilt), np.abs(spectrum), atol=1e-10)

    def test_unseen_impulse_cannot_change_spectrum_across_seam(self):
        # Lower ring brackets the rear at ±135°, upper ring is a pole.
        az = np.deg2rad([135., -135., 0., 0., 180.])
        el = np.deg2rad([0., 0., 0., 90., 45.])
        points = np.column_stack((np.sin(az) * np.cos(el), np.sin(el), -np.cos(az) * np.cos(el)))
        ir = np.array([1., 3., 5., 4., np.nan])[:, None, None] * np.ones((1, 2, 1))
        linear, rms = magnitude_targets(points, ir, [4])
        np.testing.assert_allclose(linear, 3.)
        np.testing.assert_allclose(rms, np.sqrt(10.5))


@unittest.skipUnless(os.getenv("KOKORO_ARI_DIR"), "local ARI banks not supplied")
class AriHoldout(unittest.TestCase):
    def test_elevation_transfer(self):
        banks = Path(os.environ["KOKORO_ARI_DIR"])
        # Fixture-specific regression bounds, not acceptance thresholds.
        for name, itd_limit, p95_limit, peak_limit in (
                ("nh2", 40, 1.7, 7.), ("nh4", 70, 2.6, 11.2)):
            for rate in (44100, 48000):
                with self.subTest(name=name, rate=rate):
                    report = compare(banks / f"{name}-{rate}.khrtf", None)
                    self.assertEqual(report["rate"], rate)
                    self.assertEqual(report["held_out"], 738)
                    for mode in ("renderer", "rms_blend", "minimum_phase"):
                        errors = report[mode]
                        self.assertEqual(errors["itd_abs_error_us"]["count"], 738)
                        self.assertEqual(errors["ild_abs_error_db"]["count"], 2952)
                    errors = report["renderer"]
                    self.assertLessEqual(errors["itd_abs_error_us"]["p95"], itd_limit)
                    self.assertLessEqual(errors["ild_abs_error_db"]["p95"], p95_limit)
                    self.assertLessEqual(errors["ild_abs_error_db"]["maximum"], peak_limit)
