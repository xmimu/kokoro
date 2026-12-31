"""Static per-direction checks against source measurements, independent of the resampler."""

import numpy as np


def _cues(ir, rate, delays):
    # A 100 ms transform puts both rates on an identical 10 Hz grid.
    if rate < 16000 or rate % 10 or rate // 10 < ir.shape[2]:
        raise ValueError("--measure requires rates divisible by 10, >=16 kHz and IRs <=100 ms")
    lags_us = np.arange(-1000, 1001, 2)
    low_hz = np.arange(10, 1501, 10)
    basis = np.exp(2j * np.pi * low_hz[:, None] * lags_us * 1e-6)
    lags, levels = [], []
    for start in range(0, len(ir), 64):
        block = ir[start:start + 64].astype(np.float64)
        h = np.fft.rfft(block, n=rate // 10)[..., :800]
        power = np.abs(h) ** 2
        bands = [(1, 151), (50, 100), (100, 200), (200, 400), (400, 800)]
        levels.append(np.stack([power[..., lo:hi].sum(axis=-1) for lo, hi in bands], axis=-1))

        # Cross-correlate the low band. Only the difference in extra ear delay matters.
        cross = h[:, 0, 1:151] * h[:, 1, 1:151].conj()
        if delays is not None:
            diff = delays[start:start + 64, 0] - delays[start:start + 64, 1]
            cross *= np.exp(-2j * np.pi * diff[:, None] * low_hz / rate)
        lags.append(lags_us[(cross @ basis).real.argmax(axis=1)])
    return np.concatenate(lags), np.concatenate(levels)


def _summary(errors, valid):
    selected = errors[valid]
    result = {"count": int(selected.size), "excluded": int(errors.size - selected.size)}
    if selected.size:
        worst = int(np.where(valid, errors, -1).argmax())
        result.update(median=float(np.median(selected)), p95=float(np.percentile(selected, 95)),
                      maximum=float(selected.max()), worst_row=worst // (errors.size // len(errors)))
    return result


def measure(ir, delays, source_rate, output, rate, *, detail_index=None, bands=False):
    """Return absolute ITD and ILD errors. Exclude inaudible bands from level ratios."""
    ref_lags, ref = _cues(ir, source_rate, delays)
    out_lags, out = _cues(output, rate, None)
    # Compare each band to its loudest ear across directions. Report exclusions.
    valid = np.ones_like(ref[:, 0], dtype=bool)
    for power in (ref, out):
        floor = power.max(axis=(0, 1)) * 1e-10
        valid &= (power > floor).all(axis=1)

    def ild(power):
        db = 10 * np.log10(np.maximum(power[:, :, 1:], np.finfo(float).tiny))
        return db[:, 0] - db[:, 1]

    # A peak at the edge of the lag window may be clipped.
    valid_lag = valid[:, 0] & (np.abs(ref_lags) < 1000) & (np.abs(out_lags) < 1000)
    ref_db, out_db = ild(ref), ild(out)
    result = {
        "itd_abs_error_us": _summary(np.abs(ref_lags - out_lags), valid_lag),
        "ild_abs_error_db": _summary(np.abs(ref_db - out_db), valid[:, 1:]),
    }
    labels = ("500-1000", "1000-2000", "2000-4000", "4000-8000")
    if bands:
        summaries = {}
        for j, label in enumerate(labels):
            errors = np.abs(ref_db[:, j] - out_db[:, j])
            mask = valid[:, j + 1]
            summary = _summary(errors, mask)
            summary["above_1_db"] = int(np.count_nonzero(errors[mask] > 1.))
            summaries[label] = summary
        result["ild_abs_error_by_band_db"] = summaries
    if detail_index is not None:
        i = detail_index
        result["ild_by_band_db"] = {
            band: dict(reference=float(ref_db[i, j]), predicted=float(out_db[i, j]),
                       error=float(out_db[i, j] - ref_db[i, j])) if valid[i, j + 1] else None
            for j, band in enumerate(labels)
        }
    return result


def high_band(reference, prediction, rate):
    """Per-ear 4–16 kHz log-magnitude and delay-aligned complex errors."""
    if rate < 32000 or rate % 10:
        raise ValueError("high-band measurement requires >=32 kHz divisible by 10")
    lsd, residual, levels = [], [], []
    for start in range(0, len(reference), 16):
        def transform(ir):
            return np.fft.rfft(ir[start:start+16], n=rate // 10)[..., 400:1600]

        x, y = transform(reference), transform(prediction)
        px, py = (np.sum(np.abs(h)**2, axis=-1) for h in (x, y))
        levels.append(np.stack([px, py], axis=-1))
        # Per-ear phase ramps do not change magnitude. Floor both spectra
        # at -80 dB relative to the reference peak for the log distance.
        floor = np.maximum(np.abs(x).max(axis=-1, keepdims=True) * 1e-4, 1e-30)
        db = 20 * np.log10(np.maximum(np.abs(y), floor) / np.maximum(np.abs(x), floor))
        lsd.append(np.sqrt(np.mean(db**2, axis=-1)))

        # Maximize Re(sum(X conj(Y) exp(i omega lag))) over ±1 ms, 1/8
        # sample resolution. Zero padding changes only the lag sampling.
        n = 8 * (rate // 10)
        cross = np.pad(x * y.conj(), ((0, 0), (0, 0), (400, 0)))
        corr = np.fft.irfft(cross, n=n) * (n / 2)
        radius = n // 100
        peak = np.maximum(corr[..., :radius+1].max(axis=-1), corr[..., -radius:].max(axis=-1))
        error = np.maximum(px + py - 2 * peak, 0.)
        residual.append(100 * np.sqrt(error / np.maximum(px, 1e-30)))
    levels = np.concatenate(levels)
    valid = (levels > levels.max(axis=(0, 1)) * 1e-10).all(axis=-1)
    return {"high_lsd_db": _summary(np.concatenate(lsd), valid),
            "high_aligned_rms_percent": _summary(np.concatenate(residual), valid)}


def matched_rows(rows, subset):
    """Match original measurement IDs and reject comparisons to other banks."""
    index = {r["row"]: r for r in rows}
    if not subset or len(index) != len(rows) or len({r["row"] for r in subset}) != len(subset):
        raise ValueError("expected nonempty holdouts with unique rows")
    result = []
    for r in subset:
        other = index.get(r["row"])
        if other is None or other["rate"] != r["rate"] or other["reference"] != r["reference"]:
            raise ValueError("holdouts do not share the same reference measurements")
        result.append(other)
    return result


def map_worst_rows(errors, row_ids):
    """Convert local indices to measurement IDs, including per-band summaries."""
    for summary in (*errors.values(), *errors.get("ild_abs_error_by_band_db", {}).values()):
        if "worst_row" in summary:
            summary["worst_row"] = row_ids[summary["worst_row"]]


def compare_holdout(rows, *, detail_row=None, high=False, bands=False):
    """Compare both modes to the withheld measurements, reporting original row IDs."""
    if not rows or len({row["rate"] for row in rows}) != 1:
        raise ValueError("expected held-out measurements at one sample rate")
    rate = rows[0]["rate"]
    reference = np.array([row["reference"] for row in rows]).transpose(0, 2, 1)
    index = None
    if detail_row is not None:
        index = [row["row"] for row in rows].index(detail_row)
    results = {}
    for mode in ("nearest", "spherical" if "spherical" in rows[0] else "bilinear"):
        predicted = np.array([row[mode] for row in rows]).transpose(0, 2, 1)
        errors = measure(reference, None, rate, predicted, rate, detail_index=index, bands=bands)
        if high:
            errors.update(high_band(reference, predicted, rate))
        map_worst_rows(errors, [row["row"] for row in rows])
        results[mode] = errors
    if index is not None:
        results["detail_row"] = detail_row
    return dict(sample_rate=rate, held_out=len(rows), **results)


if __name__ == "__main__":
    import argparse
    import json
    import sys
    parser = argparse.ArgumentParser(description="Compare held-out HRIR measurements from stdin")
    parser.add_argument("--row", type=int, help="show signed ILD errors for this original row ID")
    parser.add_argument("--bands", action="store_true",
                        help="report per-band ILD errors and counts above 1 dB")
    parser.add_argument("--high-band", action="store_true", help="also compare 4–16 kHz spectra")
    parser.add_argument("--match-rows", metavar="FILE",
                        help="restrict stdin to identical reference rows in this other JSONL holdout")
    args = parser.parse_args()
    rows = [json.loads(line) for line in sys.stdin]
    if args.match_rows is not None:
        with open(args.match_rows, encoding="utf-8") as other:
            rows = matched_rows(rows, [json.loads(line) for line in other])
    if args.row is not None and not any(row["row"] == args.row for row in rows):
        parser.error(f"row {args.row} was not held out")
    print(json.dumps(compare_holdout(rows, detail_row=args.row, high=args.high_band, bands=args.bands), indent=2))
