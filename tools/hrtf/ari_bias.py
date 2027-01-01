"""Measure cross-channel ARI holdout bias. Offline only, no bank is written."""

import argparse
from dataclasses import dataclass
import json
from pathlib import Path
import struct
import subprocess

import numpy as np

from metrics import _cues, _summary, high_band

SUBJECTS = {"nh2": "ari", "nh4": "nh4", "nh5": "hrtf_nh5", "nh8": "hrtf_nh8"}


@dataclass
class Holdout:
    ids: np.ndarray
    points: np.ndarray
    truth: np.ndarray
    prediction: np.ndarray
    rate: int


def coordinates(points):
    x, y, z = points.T
    return (np.degrees(np.arctan2(x, -z)).round(3),
            np.degrees(np.arctan2(y, np.hypot(x, z))).round(3))


def load(exe, bank, split, sofa=None):
    flags = [] if split == "horizontal" else ["--" + split]
    if split.startswith("scattered"):
        flags.append("--spherical")
    data = subprocess.check_output([exe, bank, *flags])
    rows = [json.loads(line) for line in data.splitlines()]
    ids = np.array([r["row"] for r in rows])
    raw = bank.read_bytes()
    n, _, size = struct.unpack_from("<III", raw, 8)
    xyz = np.frombuffer(raw[20+size:-4], "<f4").reshape(n, -1)[:, :3].astype(float)
    if sofa:
        import netCDF4
        with netCDF4.Dataset(sofa) as source:
            positions = source["SourcePosition"][:]
            channels = source["MeasurementSourceAudioChannel"][:]
        az, el = coordinates(xyz)
        expected = np.where((el+30) % 10 == 0, 1+(el+30)/10, 13+(el+25)/10)
        if (not np.allclose(el, positions[:, 1])
                or not np.allclose((az+positions[:, 0]+180) % 360, 180)
                or not np.array_equal(channels, expected)):
            raise ValueError("compiled bank and ARI channel layout do not match")
        if split == "elevation" and not np.array_equal(ids, np.flatnonzero(channels >= 13)):
            raise ValueError("expected the entire second group to be absent")

    def array(key):
        return np.array([row[key] for row in rows], dtype="<f4").transpose(0, 2, 1)

    return Holdout(ids, xyz[ids], array("reference"),
                   array("spherical" if "--spherical" in flags else "bilinear"), rows[0]["rate"])


def cues(ir, rate):
    lag, power = _cues(ir, rate, None)
    if (np.abs(lag) >= 1000).any() or (power <= power.max(axis=(0, 1))*1e-10).any():
        raise ValueError("clipped timing or inaudible band, cannot compare full split")
    return np.column_stack([lag, 10*np.log10(power[:, 0, 1:]/power[:, 1, 1:])])


def probes(points, staggered=True):
    """Two disjoint sets chosen from the angular grid before reading responses."""
    az, el = coordinates(points)
    result = []
    for offset in (0, 45):
        indices = []
        for j, angle in enumerate(np.unique(el)):
            ring = np.flatnonzero(el == angle)
            # Cardinal axes alone never observe x*z. Rotate alternate rings.
            start = (offset + (45*j if staggered else 0)) % 90
            for axis in range(start, 360, 90):
                distance = abs((az[ring] - axis + 180) % 360 - 180)
                indices.append(ring[distance.argmin()])
        result.append(np.array(indices))
    if len(np.unique(result)) != 2*len(result[0]):
        raise ValueError("not enough distinct directions for eight probes per ring")
    return result


def design(points, quadratic):
    matrix = np.column_stack([np.ones(len(points)), points])
    if not quadratic:
        return matrix
    x, y, z = points.T
    return np.column_stack([matrix, x*z, x*y, y*z, x*x-z*z, y*y-1/3])


def symmetry(points, prediction, rate):
    """No target-group observations. Suppress front/back-odd ITD terms."""
    x = design(points, True)
    reflected = design(points*np.array([1, 1, -1]), True)
    timing = cues(prediction, rate)[:, 0]
    weights = np.linalg.lstsq(x, timing, rcond=None)[0]
    delta = np.zeros((len(points), 5))
    delta[:, 0] = 0.5*(reflected - x) @ weights
    return delta


def fit(known, indices, queries, quadratic=True):
    """Only training responses enter the fit. Queries contain xyz, never IRs."""
    x = design(known.points[indices], quadratic)
    y = cues(known.truth[indices], known.rate) - cues(known.prediction[indices], known.rate)
    weights = np.linalg.lstsq(x, y, rcond=None)[0]
    return design(queries, quadratic) @ weights


def estimate(points, donors, quadratic=True):
    """Each direction is scored once, independently of its reference waveform."""
    first, second = probes(points, staggered=quadratic)
    output = np.empty((len(points), 5))
    for donor in donors:
        if not np.array_equal(points, donor.points):
            raise ValueError("all donors must share the same angular grid")
    for train, test in ((first, np.setdiff1d(np.arange(len(points)), first)), (second, first)):
        output[test] = np.median([fit(d, train, points[test], quadratic) for d in donors], axis=0)
    return output


def ring_folds(points):
    """Keep entire target rings unseen. Same 40 observations as scattered probes."""
    _, el = coordinates(points)
    rings, order = np.unique(el, return_inverse=True)
    if len(rings) != 10:
        raise ValueError("expected ten ARI target rings")
    both = np.concatenate(probes(points))
    for parity in range(2):
        yield both[order[both] % 2 != parity], np.flatnonzero(order % 2 == parity)


def blocked(known):
    delta = np.empty((len(known.points), 5))
    for train, test in ring_folds(known.points):
        delta[test] = fit(known, train, known.points[test])
    return delta


def correct(prediction, rate, delta, spectral):
    """Equal/opposite delay and optional octave EQ. Score the trimmed waveform."""
    taps = prediction.shape[-1]
    n = 2*taps
    hz = np.fft.rfftfreq(n, 1/rate)
    signed = np.array([0.5, -0.5])[None, :, None]
    delay = np.clip(delta[:, :1], -100, 100)*1e-6
    phase = -2j*np.pi*delay*hz
    if spectral:
        knots = np.array([0, 750, 1500, 3000, 6000, 12000])
        gain = np.pad(np.clip(delta[:, 1:], -3, 3), ((0, 0), (1, 1)))
        db = np.array([np.interp(hz, knots, row) for row in gain])
        phase += db * np.log(10)/20
    kernel = np.exp(phase[:, None, :]*signed)
    full = np.fft.irfft(np.fft.rfft(prediction, n=n)*kernel, n=n)
    lost = (full[..., taps:]**2).sum(axis=-1)/(full**2).sum(axis=-1)
    return full[..., :taps].astype("<f4"), float(lost.max())


def report(case, output):
    truth = cues(case.truth, case.rate)
    signed = cues(output, case.rate) - truth
    az, el = coordinates(case.points)

    def metric(column, threshold):
        error = np.abs(column)
        summary = _summary(error, np.ones_like(error, dtype=bool))
        i = summary.pop("worst_row")
        summary.update(row=int(case.ids[i]), az=float(az[i]), el=float(el[i]),
                       above=int((error > threshold).sum()))
        return summary

    sectors = np.rint(az/15).astype(int) % 24
    medians = {str(15*j): float(np.median(signed[sectors == j, 0])) for j in np.unique(sectors)}
    return dict(itd=metric(signed[:, 0], 20), median_itd_by_sector=medians, ild=metric(signed[:, 1:], 1),
                ild4=metric(signed[:, -1], 1),
                median_itd_by_ring={str(h): float(np.median(signed[el == h, 0]))
                                    for h in np.unique(el)})


def residual(case, row):
    """Per-ear best scalar is an oracle lower bound, never a candidate output."""
    i, = np.flatnonzero(case.ids == row)
    ears = []
    for ear in range(2):
        a, b = (ir[i:i+1, ear:ear+1].astype(float) for ir in (case.truth, case.prediction))
        rms = high_band(a, b, case.rate)["high_aligned_rms_percent"]["maximum"]
        x, y = (abs(np.fft.rfft(ir, n=case.rate//10)).ravel() for ir in (a, b))

        def ratio(lo, hi):
            return float(np.linalg.norm(y[lo:hi])/np.linalg.norm(x[lo:hi]))

        r = ratio(400, 1600)
        corr = (1+r*r-(rms/100)**2)/(2*r)
        lower = 100*np.sqrt(max(0., 1-max(0., corr)**2))
        ears.append(dict(rms=rms, corr=float(corr), gain_aligned_min=float(lower),
                         ratio4=ratio(400, 800), ratio8=ratio(800, 1600), ratio=r))
    return dict(row=row, ears=ears, **report(Holdout(case.ids[[i]], case.points[[i]],
                case.truth[[i]], case.prediction[[i]], case.rate), case.prediction[[i]]))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe", type=Path)
    parser.add_argument("data", type=Path)
    args = parser.parse_args()
    for rate in (44100, 48000):
        for split in ("elevation", "elevation-even", "within-odd", "within-even", "horizontal"):
            cases = {name: load(args.exe, args.data/f"{name}-{rate}.khrtf", split,
                                args.data/f"{source}.sofa") for name, source in SUBJECTS.items()}
            for name, case in cases.items():
                result = dict(name=name, rate=rate, split=split, count=len(case.ids),
                              baseline=report(case, case.prediction))
                result["probes"] = [case.ids[p].tolist() for p in probes(case.points)]
                result["linear_probes"] = [case.ids[p].tolist() for p in probes(case.points, False)]
                donors = [v for k, v in cases.items() if k != name]
                own = estimate(case.points, [case])
                other = estimate(case.points, donors)
                linear = estimate(case.points, [case], quadratic=False)
                prior = symmetry(case.points, case.prediction, case.rate)
                for key, bias, eq in (("symmetry", prior, False), ("linear", linear, True),
                                      ("transfer", other, True),
                                      ("timing", own, False),
                                      ("joint", own, True)):
                    out, lost = correct(case.prediction, rate, bias, eq)
                    result[key] = dict(**report(case, out), max_tail_loss=lost)
                if split.startswith("elevation"):
                    result["ring_probes"] = [case.ids[p].tolist()
                                             for p, _ in ring_folds(case.points)]
                    out, lost = correct(case.prediction, rate, blocked(case), False)
                    result["blocked"] = dict(**report(case, out), max_tail_loss=lost)
                if split == "horizontal" and name == "nh5":
                    result["detail"] = residual(case, 1115)
                print(json.dumps(result, allow_nan=False), flush=True)
        case = load(args.exe, args.data/f"cip8-{rate}.khrtf", "scattered=0")
        print(json.dumps(dict(name="cip8", rate=rate, split="scattered=0",
                              detail=residual(case, 950)), allow_nan=False), flush=True)


if __name__ == "__main__":
    main()
