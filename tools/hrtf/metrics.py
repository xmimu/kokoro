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


def measure(ir, delays, source_rate, output, rate):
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
    return {
        "itd_abs_error_us": _summary(np.abs(ref_lags - out_lags), valid_lag),
        "ild_abs_error_db": _summary(np.abs(ild(ref) - ild(out)), valid[:, 1:]),
    }


def compare_holdout(rows):
    """Compare both modes to the withheld measurements, reporting original row IDs."""
    if not rows or len({row["rate"] for row in rows}) != 1:
        raise ValueError("expected held-out measurements at one sample rate")
    rate = rows[0]["rate"]
    reference = np.array([row["reference"] for row in rows]).transpose(0, 2, 1)
    results = {}
    for mode in ("nearest", "bilinear"):
        predicted = np.array([row[mode] for row in rows]).transpose(0, 2, 1)
        errors = measure(reference, None, rate, predicted, rate)
        for summary in errors.values():
            if "worst_row" in summary:
                summary["worst_row"] = rows[summary["worst_row"]]["row"]
        results[mode] = errors
    return dict(sample_rate=rate, held_out=len(rows), **results)


if __name__ == "__main__":
    import json
    import sys
    print(json.dumps(compare_holdout([json.loads(line) for line in sys.stdin]), indent=2))
