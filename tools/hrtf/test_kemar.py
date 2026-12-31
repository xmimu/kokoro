"""Optional regression against the two local MIT KEMAR banks documented in HRTF.md."""

import json
import os
from pathlib import Path
import subprocess
import unittest

from metrics import compare_holdout


@unittest.skipUnless(os.getenv("KOKORO_KEMAR_DIR"), "local KEMAR banks not supplied")
class KemarHoldout(unittest.TestCase):
    def test_directional_errors(self):
        root = Path(__file__).resolve().parents[2]
        banks = Path(os.environ["KOKORO_KEMAR_DIR"]).resolve()
        for rate in (44100, 48000):
            for vertical in (False, True):
                with self.subTest(rate=rate, vertical=vertical):
                    cmd = ["cargo", "run", "--locked", "--quiet", "-p", "kokoro-hrtf",
                           "--example", "hrtf_holdout", "--", str(banks / f"kemar-{rate}.khrtf")]
                    if vertical:
                        cmd.append("--elevation")
                    lines = subprocess.check_output(cmd, cwd=root).splitlines()
                    report = compare_holdout([json.loads(line) for line in lines],
                                             detail_row=353 if vertical else None)
                    self.assertEqual(report["sample_rate"], rate)
                    count = 333 if vertical else 354
                    mode = report["bilinear"]
                    itd, ild = mode["itd_abs_error_us"], mode["ild_abs_error_db"]
                    self.assertEqual(report["held_out"], count)
                    self.assertEqual((itd["count"], ild["count"]), (count, 4 * count))
                    # Regression ceilings for this fixture, not project acceptance targets.
                    self.assertLessEqual(itd["p95"], 20 if vertical else 10)
                    self.assertLessEqual(itd["maximum"], 32 if vertical else 22)
                    self.assertLessEqual(ild["p95"], 1.75 if vertical else 0.9)
                    self.assertLessEqual(ild["maximum"], 5.4 if vertical else 3.1)
                    if vertical:
                        for band in mode["ild_by_band_db"].values():
                            self.assertLessEqual(abs(band["error"]), 1.)
