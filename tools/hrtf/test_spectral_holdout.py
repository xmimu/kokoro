"""Synthetic spectral checks and optional ARI transfer regression."""

import os
from pathlib import Path
import unittest

import numpy as np

from spectral_holdout import candidates, compare, magnitude_targets, minimum_phase, octave_gain


class SpectralHoldout(unittest.TestCase):
    def test_minimum_phase_recovers_causal_filter_without_delay(self):
        impulse = np.array([0., 0., 1., -0.4, 0.1])
        spectrum = np.fft.rfft(impulse, n=512)
        rebuilt = minimum_phase(np.abs(spectrum))
        np.testing.assert_allclose(np.fft.irfft(rebuilt)[:3], impulse[2:], atol=1e-10)
        np.testing.assert_allclose(np.abs(rebuilt), np.abs(spectrum), atol=1e-10)

    def test_octave_gain_is_bounded_and_gates_both_ears(self):
        spectrum = np.ones((4, 2, 257), complex)
        target = np.ones(spectrum.shape)
        freq = np.fft.rfftfreq(512, 1 / 48000)
        band = (freq >= 4000) & (freq < 8000)
        target[:, 0, band] = 10**(1 / 20)
        target[1, 1, band] = 0.
        target[2, 1, band] = 2.
        spectrum[3] = 0.
        with np.errstate(all="raise"):
            gain = octave_gain(spectrum, target, 48000)
        np.testing.assert_allclose(gain[0, 0, freq == 6000], 10**(0.5 / 20))
        np.testing.assert_allclose(gain[0, 1], 1.)
        np.testing.assert_allclose(gain[1:], 1.)
        np.testing.assert_allclose(gain[..., freq < 1750], 1.)
        np.testing.assert_allclose(abs(minimum_phase(gain)), gain, atol=1e-10)
        with self.assertRaises(ValueError):
            octave_gain(spectrum, target, 16000)

    def test_octave_identity_preserves_delayed_impulses_and_length(self):
        ir = np.zeros((1, 2, 127))
        ir[0, 0, 22], ir[0, 1, 41] = 0.7, 0.2
        target = abs(np.fft.rfft(ir, n=512))
        result = dict(candidates(ir, 44100, target, target))
        for mode in ("octave", "octave_minimum_phase"):
            np.testing.assert_allclose(result[mode], ir, atol=1e-12)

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
                    for mode in ("renderer", "rms_blend", "minimum_phase",
                                 "octave", "octave_minimum_phase"):
                        errors = report[mode]
                        self.assertEqual(errors["itd_abs_error_us"]["count"], 738)
                        self.assertEqual(errors["ild_abs_error_db"]["count"], 2952)
                    errors = report["renderer"]
                    self.assertLessEqual(errors["itd_abs_error_us"]["p95"], itd_limit)
                    self.assertLessEqual(errors["ild_abs_error_db"]["p95"], p95_limit)
                    self.assertLessEqual(errors["ild_abs_error_db"]["maximum"], peak_limit)

@unittest.skipUnless(os.getenv("KOKORO_ARI_VALIDATION_DIR"), "local ARI nh5/nh8 not supplied")
class IndependentAriHoldout(unittest.TestCase):
    def test_frozen_octave_comparison(self):
        banks = Path(os.environ["KOKORO_ARI_VALIDATION_DIR"])
        for name, p95, peak in (("nh5", 1.25, 3.9), ("nh8", 1.57, 5.4)):
            for rate in (44100, 48000):
                with self.subTest(name=name, rate=rate):
                    report = compare(banks / f"{name}-{rate}.khrtf", None)
                    self.assertEqual((report["held_out"], report["rate"]), (738, rate))
                    base = report["renderer"]
                    for mode in ("octave", "octave_minimum_phase"):
                        ild = report[mode]["ild_abs_error_db"]
                        self.assertEqual(ild["count"], 738 * 4)
                        self.assertLessEqual(ild["p95"], p95)
                        self.assertLessEqual(ild["maximum"], peak)
                    itd = report["octave"]["itd_abs_error_us"]
                    self.assertEqual(itd["p95"], base["itd_abs_error_us"]["p95"])
