"""Embedded Viking T regressions and optional SOFA reproduction."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from metrics import compare_holdout
import package_viking as viking


ROOT = Path(__file__).resolve().parents[2]
BANKS = ROOT / "crates/kokoro-hrtf/assets"


class VikingPackage(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.source = Path(tmp.name) / "subj_T.sofa"
        self.source.write_bytes(b"wrong measurement")
        self.out = Path(tmp.name) / "delivery"

    def test_wrong_hash_rejected_before_parsing(self):
        with patch.object(viking, "compile_bank") as compile_bank:
            with self.assertRaisesRegex(ValueError, "SHA-256"):
                viking.package(self.source, self.out)
            compile_bank.assert_not_called()
        self.assertFalse(self.out.exists())

    def test_existing_delivery_preserved(self):
        self.out.mkdir()
        marker = self.out / "keep"
        marker.write_bytes(b"existing data")
        with self.assertRaisesRegex(ValueError, "already exists"):
            viking.package(self.source, self.out)
        self.assertEqual(marker.read_bytes(), b"existing data")

    def test_second_rate_failure_does_not_publish_first(self):
        digest = hashlib.sha256(self.source.read_bytes()).hexdigest()
        with patch.object(viking, "SOURCE_SHA256", digest), patch.object(
                viking, "compile_bank", side_effect=[(b"first", {}), ValueError("second")]):
            with self.assertRaisesRegex(ValueError, "second"):
                viking.package(self.source, self.out)
        self.assertEqual(list(self.source.parent.iterdir()), [self.source])

    def test_attribution_and_changes(self):
        notice = viking.NOTICE.read_text(encoding="utf-8")
        for text in ("Spagnol", "Miccini", "Unnthórsson", "Purkhús", "Björnsson",
                     "10.5281/zenodo.4160401", "10.5281/zenodo.3249252",
                     "https://creativecommons.org/licenses/by/4.0/", "subj_T.sofa",
                     "scaled", "resampled", "24-frame delay"):
            self.assertIn(text, notice)


class VikingMeasurements(unittest.TestCase):
    @unittest.skipUnless(os.getenv("KOKORO_VIKING_DIR"), "set KOKORO_VIKING_DIR for source rebuild")
    def test_packaged_banks(self):
        data = Path(os.environ["KOKORO_VIKING_DIR"])
        sofa = data / "subj_T.sofa"
        if not sofa.is_file():
            sofa = data / "T.sofa"
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "bundle"
            report = viking.package(sofa, out)
            self.assertEqual({p.name for p in out.iterdir()},
                             {"VIKING_NOTICE.txt", "viking-t-44100.khrtf", "viking-t-48000.khrtf"})
            self.assertEqual((out / "VIKING_NOTICE.txt").read_bytes(), viking.NOTICE.read_bytes())
            for rate, taps, delay in [(44100, 166, 24), (48000, 128, 0)]:
                bank = out / f"viking-t-{rate}.khrtf"
                self.assertEqual(bank.read_bytes(), (BANKS / bank.name).read_bytes())
                info = report["banks"][bank.name]
                self.assertEqual(info["sha256"], hashlib.sha256(bank.read_bytes()).hexdigest())
                self.assertEqual(info["source"], "VIKING v2 / T")
                self.assertEqual(info["license"], "Creative Commons Attribution 4.0 International license")
                self.assertEqual((info["source_rate"], info["sample_rate"]), (48000, rate))
                self.assertEqual((info["directions"], info["taps"]), (1513, taps))
                self.assertEqual((info["filter_delay_frames"], info["max_tail_energy_fraction"]),
                                 (delay, 0))
                self.assertEqual(info["itd_abs_error_us"]["maximum"], 0)
                self.assertLess(info["ild_abs_error_db"]["maximum"], 0.0002)

    def test_embedded_banks(self):
        cmd = ["cargo", "run", "--quiet", "--locked", "-p", "kokoro-hrtf", "--example"]
        for rate, taps in [(44100, 166), (48000, 128)]:
            bank = BANKS / f"viking-t-{rate}.khrtf"
            for mode in ([], ["--bilinear"]):
                with self.subTest(rate=rate, full=mode):
                    log = subprocess.check_output(
                        [*cmd, "check_hrtf", "--", bank, *mode, "--profiles"], cwd=ROOT, text=True)
                    lines = log.splitlines()
                    self.assertEqual([line for line in lines if line.startswith("profile=")],
                                     [f"profile={p}" for p in ("Auto", "HrtfHigh", "HrtfMedium", "HrtfLow")])
                    self.assertEqual(lines.count(f"1513 directions, {taps} taps, max absolute error 0"), 4)
            vertical = set()
            for flags, count, max_itd, max_ild in [
                    ([], 756, 24, 4.81), (["--elevation"], 728, 20, 3.67),
                    (["--elevation-even"], 712, 34, 3.89)]:
                with self.subTest(rate=rate, split=flags):
                    lines = subprocess.check_output([*cmd, "hrtf_holdout", "--", bank, *flags],
                                                    cwd=ROOT)
                    rows = [json.loads(line) for line in lines.splitlines()]
                    if flags:
                        vertical.update(row["row"] for row in rows)
                    result = compare_holdout(rows, bands=True)
                    self.assertEqual((result["sample_rate"], result["held_out"]), (rate, count))
                    mode = result["bilinear"]
                    itd, ild = mode["itd_abs_error_us"], mode["ild_abs_error_db"]
                    self.assertEqual((itd["count"], ild["count"]), (count, 4 * count))
                    self.assertLessEqual(itd["p95"], 20)
                    self.assertLessEqual(ild["p95"], 1)
                    self.assertLessEqual(itd["maximum"], max_itd)
                    self.assertLessEqual(ild["maximum"], max_ild)
                    high = mode["ild_abs_error_by_band_db"]["4000-8000"]
                    self.assertLessEqual(high["p95"], 1.45 if flags else 1.49)
            self.assertEqual(len(vertical), 1440)
