"""Deterministic checks for the offline ARI channel experiment."""

import unittest

import numpy as np

from ari_bias import Holdout, correct, cues, estimate, probes, residual, ring_folds, symmetry


def synthetic():
    az, el = np.meshgrid(np.radians(np.arange(0, 360, 15)), np.radians([-30, -10, 10, 30]))
    az, el = az.ravel(), el.ravel()
    points = np.column_stack([np.sin(az)*np.cos(el), np.sin(el), -np.cos(az)*np.cos(el)])
    ref = np.zeros((len(points), 2, 64))
    ref[:, 0, 16] = 1.
    ref[:, 1, 14] = 1.
    output = np.zeros_like(ref)
    output[:, :, 15] = 1.
    return Holdout(np.arange(len(points)), points, ref, output, 48000)


class BiasTests(unittest.TestCase):
    def test_crossfit_never_reads_its_own_target(self):
        case = synthetic()
        first, second = probes(case.points)
        self.assertEqual(len(first), 16)
        self.assertFalse(set(first) & set(second))
        before = estimate(case.points, [case])
        # Change a training waveform in each fold. Its own estimate must
        # stay unchanged, while the opposite fold must see the perturbation.
        for row in (first[0], second[0]):
            other = synthetic()
            other.truth[row, 0] *= 2
            changed = estimate(case.points, [other])
            np.testing.assert_array_equal(changed[row], before[row])
            self.assertGreater(np.max(abs(changed-before)), 0.1)

    def test_whole_ring_holdout(self):
        az, el = np.meshgrid(np.radians(np.arange(0, 360, 15)), np.radians(np.arange(-25, 66, 10)))
        az, el = az.ravel(), el.ravel()
        points = np.column_stack([np.sin(az)*np.cos(el), np.sin(el), -np.cos(az)*np.cos(el)])
        seen = []
        for train, test in ring_folds(points):
            self.assertEqual(len(train), 40)
            self.assertFalse(set(el[train]) & set(el[test]))
            seen.extend(test.tolist())
        self.assertEqual(sorted(seen), list(range(len(points))))

    def test_ear_sign_and_trimmed_output(self):
        case = synthetic()
        delta = estimate(case.points, [case])
        np.testing.assert_allclose(delta[:, 0], 42)
        out, lost = correct(case.prediction, case.rate, delta, False)
        self.assertLess(lost, 1e-5)
        self.assertEqual(out.shape, case.prediction.shape)
        np.testing.assert_allclose(cues(out, case.rate)[:, 0], 42)
        delta[:, 1:] = 2
        equalized, _ = correct(case.prediction, case.rate, delta, True)
        self.assertTrue((cues(equalized, case.rate)[:, 1:] > 0).all())

    def test_front_back_prior_uses_only_prediction(self):
        case = synthetic()
        zero = symmetry(case.points, case.prediction, case.rate)
        np.testing.assert_allclose(zero, 0, atol=1e-9)
        rear = case.points[:, 2] > 0.1
        case.prediction[rear, 0, 15] = 0
        case.prediction[rear, 0, 17] = 1
        shift = symmetry(case.points, case.prediction, case.rate)
        self.assertTrue((shift[rear, 0] < 0).all())
        np.testing.assert_array_equal(shift[:, 1:], 0)

    def test_scalar_lower_bound_and_grid_guard(self):
        case = synthetic()
        case.prediction *= 2
        for ear in residual(case, 1)["ears"]:
            self.assertAlmostEqual(ear["rms"], 100)
            self.assertLess(ear["gain_aligned_min"], 1e-4)
        with self.assertRaises(ValueError):
            estimate(case.points[::-1], [case])
        with self.assertRaises(ValueError):
            probes(case.points[:4])
