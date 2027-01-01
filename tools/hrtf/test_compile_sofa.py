"""Generate synthetic NetCDF files and check the offline compiler and Rust fixture."""

import tempfile
import unittest
from pathlib import Path

import netCDF4
import numpy as np

from compile_sofa import compile_bank, process
from metrics import compare_holdout, measure

FIXTURE = Path(__file__).resolve().parents[2] / "crates/kokoro-hrtf/tests/impulses.khrtf"


def synthetic(path, *, spherical=False, shared_delay=False, ring=False):
    with netCDF4.Dataset(str(path), "w") as ds:
        ds.Conventions = "SOFA"
        ds.Version = "1.0"
        ds.SOFAConventions = "SimpleFreeFieldHRIR"
        ds.SOFAConventionsVersion = "1.0"
        ds.RoomType = "free field"
        ds.DataType = "FIR"
        ds.DatabaseName = "Kokoro synthetic"
        ds.License = "MIT"
        for name, size in dict(M=8 if ring else 3, N=3, I=1, E=1, R=2, C=3).items():
            ds.createDimension(name, size)

        def add(name, dims, data, kind=None, units=None):
            v = ds.createVariable(name, "f8", tuple(dims))
            v[:] = np.asarray(data).reshape(v.shape)
            if kind:
                v.Type = kind
            if units:
                v.Units = units

        add("ListenerPosition", "IC", [0, 0, 0], "cartesian", "metre")
        add("ListenerView", "IC", [1, 0, 0], "cartesian", "metre")
        add("ListenerUp", "IC", [0, 0, 1])
        add("EmitterPosition", "ECI", [0, 0, 0], "cartesian", "metre")
        # Deliberately put the right receiver first to catch swaps of taps or delays.
        add("ReceiverPosition", "RCI", [[0, -0.09, 0], [0, 0.09, 0]], "cartesian", "metre")
        add("Data.SamplingRate", "I", [48000], units="hertz")
        if ring:
            d = np.sqrt(0.5)
            add("SourcePosition", "MC", [[1, 0, 0], [d, -d, 0], [0, -1, 0], [-d, -d, 0],
                                         [-1, 0, 0], [-d, d, 0], [0, 1, 0], [d, d, 0]],
                "cartesian", "metre")
            add("Data.Delay", "MR", [[max(-t, 0), max(t, 0)] for t in [0, 1, 2, 1, 0, -1, -2, -1]])
            add("Data.IR", "MRN", np.tile([1, 0, 0], (8, 2, 1)))
            return
        if spherical:
            add("SourcePosition", "MC", [[-90, 0, 2], [0, 0, 2], [0, 90, 2]],
                "spherical", "degree, degree, metre")
        else:
            add("SourcePosition", "MC", [[0, -2, 0], [2, 0, 0], [0, 0, 2]], "cartesian", "metre")
        if shared_delay:
            add("Data.Delay", "IR", [0, 2])
        else:
            add("Data.Delay", "MR", [[0, 2], [1, 1], [0, 0]])
        add("Data.IR", "MRN", [[[0.75, -0.25, 0], [0.25, 0, 0]],
                               [[0.5, 0, 0], [0.5, 0, 0]],
                               [[0.125, 0, 0], [0.375, 0, 0]]])


class ImportTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.path = Path(tmp.name) / "impulses.sofa"

    def test_rust_fixture_is_reproducible(self):
        synthetic(self.path)
        binary, report = compile_bank(self.path)
        self.assertEqual(binary, FIXTURE.read_bytes())
        self.assertEqual(report["filter_delay_frames"], 0)
        self.assertEqual(report["taps"], 5)
        self.assertEqual(report["max_tail_energy_fraction"], 0)

    def test_spherical_and_shared_delay(self):
        synthetic(self.path, spherical=True, shared_delay=True)
        binary, report = compile_bank(self.path, metrics=True)
        self.assertEqual(report["itd_abs_error_us"]["maximum"], 0)
        self.assertLess(report["ild_abs_error_db"]["maximum"], 1e-10)
        records = np.frombuffer(binary[-160:-4], dtype="<f4").reshape(3, 13)
        np.testing.assert_allclose(records[:, :3], [[1, 0, 0], [0, 0, -1], [0, 1, 0]], atol=1e-6)
        np.testing.assert_array_equal(records[:, 5], [0.25, 0.5, 0.375])
        np.testing.assert_array_equal(records[:, 8], [0.75, 0.5, 0.125])

    def test_ring_fixture_and_holdout_row_numbers(self):
        synthetic(self.path, ring=True)
        binary, _ = compile_bank(self.path)
        self.assertEqual(binary, FIXTURE.with_name("ring.khrtf").read_bytes())
        ref = [[1, 1], [0, 0]]
        errors = compare_holdout([dict(row=5, rate=48000, reference=ref, bilinear=ref,
                                       nearest=[[1, 0], [0, 1]])])
        self.assertEqual(errors["nearest"]["itd_abs_error_us"]["worst_row"], 5)
        self.assertGreater(errors["nearest"]["itd_abs_error_us"]["median"], 0)
        self.assertEqual(errors["bilinear"]["itd_abs_error_us"]["maximum"], 0)

    def test_cube_fixture(self):
        synthetic(self.path, ring=True)
        with netCDF4.Dataset(str(self.path), "r+") as ds:
            ds["SourcePosition"][:] = [[x, y, z] for x in (-1, 1)
                                       for y in (-1, 1) for z in (-1, 1)]
        binary, _ = compile_bank(self.path)
        self.assertEqual(binary, FIXTURE.with_name("cube.khrtf").read_bytes())

    def test_holdout_signed_bands_use_original_row_and_exclusion_mask(self):
        ref = [[1, 1], [0, 0]]
        rows = [dict(row=7, rate=48000, reference=ref, nearest=ref, bilinear=ref),
                dict(row=353, rate=48000, reference=ref, nearest=[[1, 0], [0, 0]],
                     bilinear=[[1, 2], [0, 0]])]
        report = compare_holdout(rows, detail_row=353, bands=True)
        for summary in report["nearest"]["ild_abs_error_by_band_db"].values():
            self.assertEqual((summary["excluded"], summary["above_1_db"]), (1, 0))
        for summary in report["bilinear"]["ild_abs_error_by_band_db"].values():
            self.assertEqual((summary["count"], summary["above_1_db"]), (2, 1))
            self.assertEqual(summary["worst_row"], 353)
            self.assertAlmostEqual(summary["maximum"], 6.020599913)
        self.assertEqual(report["detail_row"], 353)
        self.assertIsNone(report["nearest"]["ild_by_band_db"]["4000-8000"])
        bands = report["bilinear"]["ild_by_band_db"]
        self.assertEqual(len(bands), 4)
        for band in bands.values():
            self.assertAlmostEqual(band["error"], -6.020599913)

    def test_invalid_geometry_and_data(self):
        for name, index, value, reason in [
            ("ListenerView", (0, 0), -1, "ListenerView"),
            ("ReceiverPosition", (0, 1, 0), 0.1, "ear order"),
            ("SourcePosition", (1, 0), 3, "radius"),
            ("SourcePosition", (1, slice(None)), [0, -2, 0], "duplicate"),
            ("Data.Delay", (0, 1), -1, "negative"),
            ("Data.Delay", (0, 0), 256, "budget"),
            ("Data.SamplingRate", 0, 44100.25, "constant integer"),
            ("Data.IR", (1, 1, 1), np.nan, "non-finite"),
            ("Data.IR", (0, 0, 0), 17, "L1"),
            ("Data.IR", 1, 0, "silent direction"),
        ]:
            with self.subTest(name=name, reason=reason):
                synthetic(self.path)
                with netCDF4.Dataset(self.path, "r+") as ds:
                    ds[name][index] = value
                with self.assertRaisesRegex(ValueError, reason):
                    compile_bank(self.path)

    def test_units_and_convention(self):
        for name, unit in [("SourcePosition", "radian, radian, metre"),
                           ("Data.Delay", "seconds"), ("Data.SamplingRate", "kHz")]:
            synthetic(self.path, spherical=True)
            with netCDF4.Dataset(self.path, "r+") as ds:
                ds[name].Units = unit
            with self.assertRaisesRegex(ValueError, name):
                compile_bank(self.path)
        synthetic(self.path)
        with netCDF4.Dataset(self.path, "r+") as ds:
            ds.SOFAConventions = "GeneralFIR"
        with self.assertRaisesRegex(ValueError, "SimpleFreeFieldHRIR"):
            compile_bank(self.path)


class ProcessingTests(unittest.TestCase):
    def test_metrics_detect_timing_and_level_error_and_report_silent_bands(self):
        ir = np.zeros((2, 2, 10))
        ir[:, :, 0] = 1.0
        ir[1, 0] = 0
        out = ir.copy()
        out[0, 0, [0, 6]] = [0.0, 0.5]
        report = measure(ir, np.zeros((2, 2)), 48000, out, 48000)
        self.assertEqual(report["itd_abs_error_us"]["excluded"], 1)
        self.assertEqual(report["ild_abs_error_db"]["excluded"], 4)
        self.assertAlmostEqual(report["itd_abs_error_us"]["maximum"], 125, delta=1.0)
        self.assertAlmostEqual(report["ild_abs_error_db"]["maximum"], 6.0206, places=4)

    def test_fractional_delay_and_rate_conversion_preserve_gain_and_relative_timing(self):
        for ratio in (1.0, 48000 / 44100, 2.0, 0.5):
            with self.subTest(ratio=ratio):
                ir = np.array([[[0.5], [0.25]]])
                delays = np.array([[0.25, 2.75]])
                out, guard, gain, loss = process(ir, delays, ratio, 0, None)
                self.assertEqual((gain, loss), (1, 0))
                np.testing.assert_allclose(out.sum(axis=-1), ir[:, :, 0], atol=1e-6)
                centroid = out @ np.arange(out.shape[-1]) / out.sum(axis=-1)
                np.testing.assert_allclose(centroid, guard + delays * ratio, atol=1e-4)

    def test_downsample_suppresses_out_of_band_energy(self):
        ir = np.tile((-1.) ** np.arange(160), (1, 2, 1))
        out, guard, _, _ = process(ir, np.zeros((1, 2)), 0.5, 0, None)
        self.assertLess(np.max(np.abs(out[:, :, 2 * guard:80])), 1e-4)

    def test_tail_budget_is_per_ear_and_normalization_is_global(self):
        ir = np.zeros((1, 2, 512))
        ir[0, 0, 0] = 20
        ir[0, 1, [0, 300]] = [3, 1]
        delays = np.zeros((1, 2))
        with self.assertRaisesRegex(ValueError, "right ear"):
            process(ir, delays, 1, 0.09, 10)
        out, guard, gain, loss = process(ir, delays, 1, 0.1, 10)
        self.assertEqual((guard, gain, loss), (0, 0.5, 0.1))
        np.testing.assert_array_equal(out[0, :, 0], [10, 1.5])


if __name__ == "__main__":
    unittest.main()
