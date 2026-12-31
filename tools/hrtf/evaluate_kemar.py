"""Compare baseline and reloaded calibrated KEMAR filters under identical masks."""

import argparse
import json
from pathlib import Path
import subprocess
import tempfile

import numpy as np

from compile_sofa import encode_bank, require
from kemar_calibration import elevation, read_reference
from metrics import high_band, map_worst_rows, measure
from refine_kemar import (EXAMPLES, MIT_SHA256, midpoints, original, publish, refine, sample,
                          unit_vectors)


def reconstruct(reference, info, points, ir, queries, minimum):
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
                        minimum=minimum)
        path = root / "predicted.khrtf"
        publish(path, info, normalized, ir, extra, result)
        return base, sample(path, queries)


def score(rate, held, truth, baseline, predicted):
    def report(out):
        result = measure(truth, None, rate, out, rate, bands=True)
        result.update(high_band(truth, out, rate))
        map_worst_rows(result, held.tolist())
        for row in (350, 353):
            index = np.flatnonzero(held == row)
            if len(index):
                detail = measure(truth[index], None, rate, out[index], rate, detail_index=0)
                result[str(row)] = detail["ild_by_band_db"]
        return result

    return dict(rate=rate, count=len(held), baseline=report(baseline), calibrated=report(predicted))


def evaluate(reference, rate, split, *, minimum=False):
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
        pairs.append(reconstruct(reference, info, points[keep], ir[keep], points[group], minimum))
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
    args = parser.parse_args()
    ref = read_reference(args.source)
    splits = ["horizontal", "elevation", "elevation-even"]
    if args.single:
        splits.append("single")
    for rate in MIT_SHA256:
        for split in splits:
            result = evaluate(ref, rate, split, minimum=args.minimum_phase)
            result.update(split=split, minimum_phase=args.minimum_phase)
            print(json.dumps(result, allow_nan=False), flush=True)
