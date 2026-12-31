"""Offline split-band diagnostics for Rust HRTF holdouts. No filters are written."""

import argparse
import json
from pathlib import Path
import struct
import subprocess

import numpy as np

from evaluate_kemar import reconstruct
from kemar_calibration import read_reference
from metrics import _cues, _summary, high_band, matched_rows
from refine_kemar import EXAMPLES, original


def spectral(reference, output, rate):
    # Share the 4–16 kHz floor in metrics.high_band, even for the two subbands.
    blocks = []
    for start in range(0, len(reference), 32):
        x, y = (np.abs(np.fft.rfft(a[start:start+32], n=rate // 10)[..., 400:1600])
                for a in (reference, output))
        floor = np.maximum(x.max(axis=-1, keepdims=True) * 1e-4, 1e-30)
        db = 20 * np.log10(np.maximum(y, floor) / np.maximum(x, floor))
        fields = [(a*a).sum(axis=-1) for a in (x, y)]
        for band in (slice(None, 400), slice(400, None), slice(None)):
            fields.append(np.sqrt(np.mean(db[..., band]**2, axis=-1)))
        blocks.append(np.stack(fields, axis=-1))
    fields = np.concatenate(blocks)
    levels = fields[..., :2]
    return fields[..., 2:], (levels > levels.max(axis=(0, 1)) * 1e-10).all(axis=-1)


def analyze(ids, points, reference, output, rate, details):
    lag, power = _cues(reference, rate, None)
    predicted, other = _cues(output, rate, None)
    valid = np.logical_and.reduce([(p > p.max(axis=(0, 1))*1e-10).all(axis=1)
                                   for p in (power, other)])
    valid[:, 0] &= (np.abs(lag) < 1000) & (np.abs(predicted) < 1000)
    gain = 10 * np.log10(np.maximum(other, 1e-300) / np.maximum(power, 1e-300))
    ild = gain[:, 0] - gain[:, 1]
    lsd, audible = spectral(reference, output, rate)
    x, y, z = points[ids].astype(float).T
    heights = np.degrees(np.arctan2(y, np.hypot(x, z))).round(3)

    def group(mask):
        def report(error, ok):
            summary = _summary(np.abs(error[mask]), ok[mask])
            if "worst_row" in summary:
                summary["worst_row"] = int(ids[mask][summary["worst_row"]])
            return summary

        result = dict(itd=report(predicted-lag, valid[:, 0]),
                      ild=report(ild[:, 1:], valid[:, 1:]),
                      ild4=report(ild[:, 4], valid[:, 4]),
                      ild4_above_1=int((mask & valid[:, 4] & (abs(ild[:, 4]) > 1)).sum()),
                      itd_above_100=int((mask & valid[:, 0] & (abs(predicted-lag) > 100)).sum()))
        for i, name in enumerate(("lsd4", "lsd8", "lsd")):
            result[name] = report(lsd[..., i], audible)
        return result

    result = dict(all=group(np.ones(len(ids), dtype=bool)), rows={},
                  low=group(heights < -50), rest=group(heights >= -50),
                  rings={str(h): group(heights == h) for h in np.unique(heights)})
    for row in details:
        i, = np.flatnonzero(ids == row)
        aligned = []
        for ear in range(2):
            a, b = (ir[i:i+1, ear:ear+1] for ir in (reference, output))
            rms = high_band(a, b, rate)["high_aligned_rms_percent"].get("maximum")
            ratio = np.linalg.norm(np.fft.rfft(b, n=rate//10)[..., 400:1600]) / max(
                np.linalg.norm(np.fft.rfft(a, n=rate//10)[..., 400:1600]), 1e-30)
            # Unit-energy correlation is invariant to a positive overall gain.
            corr = None if rms is None else float((1 + ratio**2 - (rms/100)**2)/(2*ratio))
            aligned.append(dict(rms=rms, ratio=float(ratio), correlation=corr))
        result["rows"][row] = dict(elevation=float(heights[i]),
                                    azimuth=float(np.degrees(np.arctan2(x[i], -z[i]))),
                                    itd=[int(lag[i]), int(predicted[i])],
                                    valid=valid[i].tolist(), gain=gain[i, :, 1:].tolist(),
                                    ild=ild[i, 1:].tolist(), lsd=lsd[i].tolist(), aligned=aligned)
    return result


def paired_lsd(reference, baseline, calibrated, rate):
    before, a = spectral(reference, baseline, rate)
    after, b = spectral(reference, calibrated, rate)
    delta = (after - before)[a & b]
    return {key: dict(count=len(delta), worse=int((delta[:, i] > 0).sum()),
                      worse_above_1=int((delta[:, i] > 1).sum()),
                      better_above_1=int((delta[:, i] < -1).sum()))
            for i, key in enumerate(("lsd4", "lsd8", "lsd"))}


def neighbors(row, points, ir, rate):
    """Nearby measured directions in the full original bank, including held rows."""
    indices = np.argsort(np.linalg.norm(points - points[row], axis=-1), kind="stable")[:11]
    lag, power = _cues(ir[indices], rate, None)
    x, y, z = points[indices].astype(float).T
    level = 10 * np.log10(np.maximum(power[..., 4], 1e-300))
    return [dict(row=int(index), azimuth=float(np.degrees(np.arctan2(x[i], -z[i]))),
                 elevation=float(np.degrees(np.arctan2(y[i], np.hypot(x[i], z[i])))),
                 itd=int(lag[i]), relative4=(level[i]-level[0]).tolist())
            for i, index in enumerate(indices)]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bank", type=Path)
    parser.add_argument("--split", default="elevation")
    parser.add_argument("--row", action="append", default=[], type=int)
    parser.add_argument("--calibrate", type=Path, help="local CIPIC 165 SOFA for MIT fixture")
    args = parser.parse_args()
    spherical = args.split.startswith("scattered")

    def holdout(split):
        flags = [] if split == "horizontal" else ["--" + split]
        if spherical:
            flags.append("--spherical")
        lines = subprocess.check_output([EXAMPLES / "hrtf_holdout", args.bank, *flags])
        return [json.loads(line) for line in lines.splitlines()]

    rows = holdout(args.split)
    ids = np.array([r["row"] for r in rows])
    rate = rows[0]["rate"]
    raw = args.bank.read_bytes()
    count, taps, size = struct.unpack_from("<III", raw, 8)
    data = np.frombuffer(raw[20+size:-4], "<f4").reshape(count, -1)
    points = data[:, :3]

    def array(records, key):
        return np.array([r[key] for r in records], dtype="<f4").transpose(0, 2, 1)

    truth = array(rows, "reference")
    label = "spherical" if spherical else "bilinear"
    outputs = {name: array(rows, name) for name in ("nearest", label)}
    if args.split.startswith("within-"):
        split = "elevation" if args.split == "within-odd" else "elevation-even"
        outputs["across"] = array(matched_rows(holdout(split), rows), label)
    if args.calibrate:
        if args.split not in ("elevation", "elevation-even", "horizontal"):
            parser.error("calibration requires a regular split")
        bank, info, directions, ir = original(rate)
        if not bank.samefile(args.bank):
            parser.error("use the MIT fixture for calibration")
        keep = np.setdiff1d(np.arange(count), ids)
        base, outputs["calibrated"] = reconstruct(read_reference(args.calibrate), info,
                                                  directions[keep], ir[keep], points[ids], False)
        if not np.array_equal(base, outputs[label]):
            raise ValueError("calibration baseline differs from Rust holdout")
    result = {key: analyze(ids, points, truth, out, rate, args.row)
              for key, out in outputs.items()}
    if args.calibrate:
        result["calibrated"]["paired"] = paired_lsd(truth, base, outputs["calibrated"], rate)
    for row in args.row:
        result[label]["rows"][row]["neighbors"] = neighbors(
            row, points, data[:, 3:].reshape(count, 2, taps), rate)
    print(json.dumps(result, allow_nan=False))


if __name__ == "__main__":
    main()
