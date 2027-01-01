import unittest

import numpy as np

from diagnose_holdout import analyze
from metrics import high_band, measure


class Diagnostics(unittest.TestCase):
    def test_original_ids_and_signed_ear_levels(self):
        points = np.array([[0., 0., -1.], [0., -1., 0.]])
        reference = np.zeros((2, 2, 32))
        reference[:, :, 1] = 1.
        output = reference.copy()
        output[0, 1] *= 2
        result = analyze(np.array([1, 0]), points, reference, output, 48000, [1])
        self.assertEqual(result["low"]["ild4"]["worst_row"], 1)
        self.assertEqual(result["rest"]["ild4_above_1"], 0)
        row = result["rows"][1]
        self.assertAlmostEqual(row["ild"][-1], -20*np.log10(2))
        self.assertAlmostEqual(row["aligned"][1]["correlation"], 1)
        self.assertAlmostEqual(row["aligned"][1]["rms"], 100)

    def test_same_masks_as_standard_metrics(self):
        rng = np.random.default_rng(0)
        reference, output = rng.normal(size=(2, 34, 2, 90))
        output[3, 0] = 0
        points = np.tile([0., 0., -1.], (34, 1))
        result = analyze(np.arange(34), points, reference, output, 44100, [])["all"]
        standard = measure(reference, None, 44100, output, 44100, bands=True)
        for key, expected in (("ild4", standard["ild_abs_error_by_band_db"]["4000-8000"]),
                              ("lsd", high_band(reference, output, 44100)["high_lsd_db"]),
                              ("itd", standard["itd_abs_error_us"])):
            for field in ("count", "excluded", "p95", "maximum", "worst_row"):
                self.assertAlmostEqual(result[key][field], expected[field])
