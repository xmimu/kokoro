"""Compare baseline and reloaded calibrated KEMAR filters under identical masks."""

import argparse
import json
from pathlib import Path
import subprocess
import tempfile

import numpy as np

from compile_sofa import encode_bank, require
from kemar_calibration import elevation, read_reference
from metrics import _summary, high_band, map_worst_rows, measure
from refine_kemar import (EXAMPLES, MIT_SHA256, midpoints, original, publish, refine, sample,
                          unit_vectors)


def reconstruct(reference, info, points, ir, queries, minimum, ild_only=False):
    """Only retained waveforms enter the on-disk bank and the calibrator."""
    with tempfile.TemporaryDirectory() as temp:
        root = Path(temp)
        train = root / "retained.khrtf"
        # hrtf_holdout builds the training bank from already normalized
        # HrirBank::measurements(). Match that intermediate f32 rounding.
        normalized = unit_vectors(points)
        train.write_bytes(encode_bank(normalized, ir, info))
        base = sample(train, queries)
        # Generate the same grid as the deliverable, without accessing
        # test coordinates. A held azimuth need not be a new grid knot.
        extra = midpoints(points)
        result = refine(reference, points, ir, extra, sample(train, extra), info["sample_rate"],
                        minimum=minimum, ild_only=ild_only)
        path = root / "predicted.khrtf"
        publish(path, info, normalized, ir, extra, result)
        return base, sample(path, queries)


def treble_errors(truth, prediction, rate):
    """Separate the two octaves without changing the four-band ILD gate."""
    bands = {}
    x, y = [np.fft.rfft(ir.astype(float), n=rate//10)[..., 400:1600]
            for ir in (truth, prediction)]
    # Match high_band's -80 dB per-ear floor over the full 4–16 kHz range.
    floor = np.maximum(np.abs(x).max(axis=-1, keepdims=True) * 1e-4, 1e-30)
    db = 20 * np.log10(np.maximum(np.abs(y), floor) / np.maximum(np.abs(x), floor))
    for name, bins in (("4000-8000", slice(0, 400)), ("8000-16000", slice(400, 1200))):
        power = np.stack([(np.abs(h[..., bins])**2).sum(-1) for h in (x, y)], axis=-1)
        valid = (power > power.max(axis=(0, 1)) * 1e-10).all(-1)
        lsd = np.sqrt(np.mean(db[..., bins]**2, axis=-1))
        result = _summary(lsd, valid)
        if result["count"]:
            result["worst_ear"] = ("left", "right")[np.where(valid, lsd, -1).argmax() % 2]
        bands[name] = result
        if name == "8000-16000":
            levels = 10 * np.log10(np.maximum(power, np.finfo(float).tiny))
            ild = levels[:, 0] - levels[:, 1]
            extra_ild = _summary(np.abs(ild[:, 0] - ild[:, 1]), valid.all(-1))
    return dict(lsd_by_band_db=bands, ild_8000_16000_abs_error_db=extra_ild)


def score(rate, held, truth, baseline, predicted):
    def report(out):
        result = measure(truth, None, rate, out, rate, bands=True)
        result.update(high_band(truth, out, rate))
        result.update(treble_errors(truth, out, rate))
        map_worst_rows(result, held.tolist())
        map_worst_rows(result["lsd_by_band_db"], held.tolist())
        for row in (350, 353):
            index = np.flatnonzero(held == row)
            if len(index):
                detail = measure(truth[index], None, rate, out[index], rate, detail_index=0)
                result[str(row)] = detail["ild_by_band_db"]
        return result

    return dict(rate=rate, count=len(held), baseline=report(baseline), calibrated=report(predicted))


def evaluate(reference, rate, split, *, minimum=False, ild_only=False):
    bank, info, points, ir = original(rate)
    if split == "single":
        # All other rings remain available, including both boundary rings.
        heights = elevation(points.astype(float))
        groups = [np.flatnonzero(heights == level) for level in np.unique(heights)[1:-1]]
    else:
        flags = [] if split == "horizontal" else ["--" + split]
        rows = subprocess.check_output([EXAMPLES / "hrtf_holdout", bank, *flags]).splitlines()
        rows = [json.loads(row) for row in rows]
        groups = [np.array([row["row"] for row in rows])]
    pairs = []
    for group in groups:
        keep = np.setdiff1d(np.arange(len(points)), group)
        pairs.append(reconstruct(reference, info, points[keep], ir[keep], points[group],
                                 minimum, ild_only))
    held = np.concatenate(groups)
    base, out = (np.concatenate(mode) for mode in zip(*pairs))
    if split != "single":
        expected = np.array([r["bilinear"] for r in rows], dtype="<f4").transpose(0, 2, 1)
        require(np.array_equal(base, expected), "baseline differs from Rust holdout")
    return score(rate, held, ir[held], base, out)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="local CIPIC subject_165.sofa")
    parser.add_argument("--single", action="store_true", help="also remove one ring at a time")
    parser.add_argument("--minimum-phase", action="store_true", help="compare causal EQ instead")
    parser.add_argument("--ild-only", action="store_true",
                        help="ablation: disable the retained-grid treble envelope")
    args = parser.parse_args()
    ref = read_reference(args.source)
    splits = ["horizontal", "elevation", "elevation-even"]
    if args.single:
        splits.append("single")
    for rate in MIT_SHA256:
        for split in splits:
            result = evaluate(ref, rate, split, minimum=args.minimum_phase, ild_only=args.ild_only)
            result.update(split=split, minimum_phase=args.minimum_phase, ild_only=args.ild_only)
            print(json.dumps(result, allow_nan=False), flush=True)
