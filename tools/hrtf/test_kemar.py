"""Regression against the two shipped MIT KEMAR banks documented in HRTF.md."""

import json
import os
from pathlib import Path
import subprocess
import unittest

from metrics import compare_holdout


DEFAULT_BANKS = Path(__file__).resolve().parents[2] / "crates/kokoro-hrtf/assets"


class KemarHoldout(unittest.TestCase):
    def test_directional_errors(self):
        root = Path(__file__).resolve().parents[2]
        banks = Path(os.getenv("KOKORO_KEMAR_DIR", DEFAULT_BANKS)).resolve()
        for rate in (44100, 48000):
            for vertical in (False, True):
                with self.subTest(rate=rate, vertical=vertical):
                    cmd = ["cargo", "run", "--locked", "--quiet", "-p", "kokoro-hrtf",
                           "--example", "hrtf_holdout", "--", str(banks / f"kemar-{rate}.khrtf")]
                    if vertical:
                        cmd.append("--elevation")
                    lines = subprocess.check_output(cmd, cwd=root).splitlines()
                    rows = [json.loads(line) for line in lines]
                    report = compare_holdout(rows, detail_row=353 if vertical else None,
                                             bands=vertical)
                    self.assertEqual(report["sample_rate"], rate)
                    count = 333 if vertical else 354
                    mode = report["bilinear"]
                    itd, ild = mode["itd_abs_error_us"], mode["ild_abs_error_db"]
                    self.assertEqual(report["held_out"], count)
                    self.assertEqual((itd["count"], ild["count"]), (count, 4 * count))
                    # Regression ceilings for this fixture, not project acceptance targets.
                    self.assertLessEqual(itd["p95"], 20 if vertical else 10)
                    self.assertLessEqual(itd["maximum"], 32 if vertical else 22)
                    self.assertLessEqual(ild["p95"], 1.45 if vertical else 0.9)
                    self.assertLessEqual(ild["maximum"], 3.9 if vertical else 3.1)
                    if vertical:
                        counts = mode["ild_abs_error_by_band_db"].values()
                        self.assertLessEqual(sum(b["above_1_db"] for b in counts), 164)
                        detail = compare_holdout(rows, detail_row=350)["bilinear"]["ild_by_band_db"]
                        self.assertLessEqual(abs(detail["4000-8000"]["error"]), 2.0)
                        target = [r for r in rows if r["row"] == 350]
                        timing = compare_holdout(target)["bilinear"]["itd_abs_error_us"]
                        self.assertLessEqual(timing["maximum"], 12)
                        for band in mode["ild_by_band_db"].values():
                            self.assertLessEqual(abs(band["error"]), 1.)

    def test_complementary_elevation_split(self):
        root = Path(__file__).resolve().parents[2]
        banks = Path(os.getenv("KOKORO_KEMAR_DIR", DEFAULT_BANKS)).resolve()
        for rate in (44100, 48000):
            cmd = ["cargo", "run", "--locked", "--quiet", "-p", "kokoro-hrtf",
                   "--example", "hrtf_holdout", "--", str(banks / f"kemar-{rate}.khrtf")]

            def read(flag):
                return [json.loads(line) for line in
                        subprocess.check_output([*cmd, flag], cwd=root).splitlines()]

            even = read("--elevation-even")
            odd = read("--elevation")
            self.assertEqual((len(even), len(odd)), (320, 333))
            self.assertEqual(len({r["row"] for r in even + odd}), 653)
            result = compare_holdout(even, bands=True)["bilinear"]
            self.assertLessEqual(result["itd_abs_error_us"]["p95"], 20)
            self.assertLessEqual(result["itd_abs_error_us"]["maximum"], 32)
            self.assertLessEqual(result["ild_abs_error_db"]["p95"], 1.54 if rate == 44100 else 1.46)
            self.assertLessEqual(result["ild_abs_error_db"]["maximum"], 6.5 if rate == 44100 else 6.1)
            self.assertLessEqual(sum(b["above_1_db"] for b in
                                     result["ild_abs_error_by_band_db"].values()), 120)
            treble = result["ild_abs_error_by_band_db"]["4000-8000"]
            self.assertLessEqual(treble["p95"], 2.15)
