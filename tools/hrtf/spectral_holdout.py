"""Offline spectral alternatives for the Rust whole-elevation holdout.

Only the retained rings supply spectra. Both alternatives use timing from
the renderer's prediction, never from the withheld reference.
"""

import argparse
import json
from pathlib import Path
import struct
import subprocess

import numpy as np

from metrics import _cues, measure


def magnitude_targets(points, ir, held):
    """Linear magnitude and RMS spectra on the remaining azimuth rings."""
    x, y, z = points.T
    elevation = np.arctan2(y, np.hypot(x, z))
    azimuth = np.arctan2(x, -z)
    keep = np.setdiff1d(np.arange(len(ir)), held)
    order = keep[np.argsort(elevation[keep])]
    rings = []
    while len(order):
        count = np.searchsorted(elevation[order], elevation[order[0]] + 1e-5, side="right")
        rings.append(order[:count])
        order = order[count:]
    levels = np.array([elevation[r[0]] for r in rings])
    magnitude = np.abs(np.fft.rfft(ir[keep], n=512))
    targets = []
    for row in held:
        k = np.searchsorted(levels, elevation[row])
        if not 0 < k < len(levels):
            raise ValueError("expected whole interior rings to be withheld")
        t = (elevation[row] - levels[k - 1]) / (levels[k] - levels[k - 1])
        linear, power = 0., 0.
        for ring, weight in ((rings[k - 1], 1 - t), (rings[k], t)):
            delta = (azimuth[ring] - azimuth[row]) % (2 * np.pi)
            left, right = delta.argmax(), delta.argmin()
            span = 2 * np.pi - delta[left] + delta[right]
            for pos, w in ((left, delta[right] / span), (right, (2 * np.pi - delta[left]) / span)):
                m = magnitude[np.searchsorted(keep, ring[pos])]
                linear += weight * w * m
                power += weight * w * m**2
        targets.append((linear, np.sqrt(power)))
    return np.stack(targets, axis=1)


def minimum_phase(magnitude):
    # Causal real cepstrum. Keep DC and Nyquist once.
    cep = np.fft.irfft(np.log(np.maximum(magnitude, 1e-12)))
    half = cep.shape[-1] // 2
    cep[..., 1:half] *= 2
    cep[..., half + 1:] = 0
    return np.exp(np.fft.rfft(cep))


def candidates(prediction, rate, linear, rms):
    taps = prediction.shape[-1]
    spectrum = np.fft.rfft(prediction, n=512)
    blend = 0.75 * spectrum + 0.25 * rms * np.exp(1j * np.angle(spectrum))
    yield "rms_blend", np.fft.irfft(blend)[..., :taps]

    # Place each minimum-phase peak at the predicted peak, then restore
    # the predicted low-band ITD with opposite fractional ear shifts.
    h = minimum_phase(linear)
    shift = np.abs(prediction).argmax(-1) - np.abs(np.fft.irfft(h)).argmax(-1)
    omega = 2j * np.pi * np.fft.rfftfreq(512)
    h *= np.exp(-omega * shift[..., None])
    target, _ = _cues(prediction, rate, None)
    for _ in range(2):
        actual, _ = _cues(np.fft.irfft(h)[..., :taps], rate, None)
        offset = (actual - target) * rate * 1e-6
        h *= np.exp(omega * offset[:, None, None] * np.array([[0.5], [-0.5]]))
    yield "minimum_phase", np.fft.irfft(h)[..., :taps]


def compare(path, detail_row):
    # The example validates KHRF v1, supplies the exact split and renders
    # the training bank before we read its packed direction/ear records.
    cmd = ["cargo", "run", "--quiet", "--locked", "-p", "kokoro-hrtf", "--example",
           "hrtf_holdout", "--", str(path.resolve()), "--elevation"]
    lines = subprocess.check_output(cmd, cwd=Path(__file__).resolve().parents[2]).splitlines()
    rows = [json.loads(line) for line in lines]
    rate = rows[0]["rate"]
    held = [r["row"] for r in rows]
    index = None if detail_row is None else held.index(detail_row)
    prediction = np.array([r["bilinear"] for r in rows]).transpose(0, 2, 1)
    raw = path.read_bytes()
    count, taps, metadata = struct.unpack_from("<III", raw, 8)
    records = np.frombuffer(raw, "<f4", offset=20 + metadata, count=count * (3 + 2 * taps))
    records = records.reshape(count, -1).astype(float)
    ir = records[:, 3:].reshape(count, 2, taps)
    targets = magnitude_targets(records[:, :3], ir, held)
    result = dict(rate=rate, held_out=len(held), detail_row=detail_row)
    for name, output in [("renderer", prediction), *candidates(prediction, rate, *targets)]:
        errors = measure(ir[held], None, rate, output, rate, detail_index=index)
        for summary in errors.values():
            if "worst_row" in summary:
                summary["worst_row"] = held[summary["worst_row"]]
        result[name] = errors
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("path", type=Path)
    parser.add_argument("--row", type=int)
    args = parser.parse_args()
    print(json.dumps(compare(args.path, args.row), indent=2, allow_nan=False))
