"""Offline spectral alternatives for the Rust whole-elevation holdout.

Only the retained rings supply spectra. All candidates use the renderer's
prediction for timing. Withheld waveforms are used only for scoring.
"""

import argparse
import json
from itertools import chain
from pathlib import Path
import struct
import subprocess

import numpy as np

from metrics import _cues, high_band, map_worst_rows, measure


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


def octave_gain(spectrum, target, rate):
    """Smooth, bounded energy matching in the 2–4, 4–8 and 8–16 kHz octaves."""
    if rate < 32000:
        raise ValueError("octave reconstruction requires at least 32 kHz")
    freq = np.fft.rfftfreq(2 * (spectrum.shape[-1] - 1), 1 / rate)

    def rise(edge):
        t = np.clip((freq / edge - 0.875) * 4, 0., 1.)
        return 0.5 - 0.5 * np.cos(np.pi * t)

    db = np.zeros_like(spectrum.real)
    for low in (2000, 4000, 8000):
        bins = (freq >= low) & (freq < 2 * low)
        # Preserve both ears if either lacks meaningful energy. Share a
        # confidence factor so a deep notch in one ear gates the pair.
        predicted = np.sum(abs(spectrum[..., bins])**2, axis=-1)
        desired = np.sum(target[..., bins]**2, axis=-1)
        floor = np.maximum(predicted, desired).max(axis=1, keepdims=True) * 1e-10
        valid = (np.minimum(predicted, desired) > floor).all(axis=1, keepdims=True)
        ratio = np.divide(desired, predicted, out=np.ones_like(desired), where=valid)
        delta = 10 * np.log10(ratio)
        confidence = np.clip((3 - np.max(abs(delta), axis=1, keepdims=True)) / 2, 0., 1.)
        db += (0.5 * confidence * delta)[..., None] * (rise(low) - rise(2 * low))
    return 10**(db / 20)


def candidates(prediction, rate, linear, rms):
    taps = prediction.shape[-1]
    spectrum = np.fft.rfft(prediction, n=512)
    blend = 0.75 * spectrum + 0.25 * rms * np.exp(1j * np.angle(spectrum))
    yield "rms_blend", np.fft.irfft(blend)[..., :taps]

    if rate >= 32000:
        gain = octave_gain(spectrum, linear, rate)
        # Apply the same envelope with either zero phase or the causal
        # minimum-phase correction. Keep the original propagation delay.
        yield "octave", np.fft.irfft(spectrum * gain)[..., :taps]
        yield "octave_minimum_phase", np.fft.irfft(spectrum * minimum_phase(gain))[..., :taps]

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


def compare(path, detail_row, *, even=False, high=False):
    # The example validates KHRF v1, supplies the exact split and renders
    # the training bank before we read its packed direction/ear records.
    cmd = ["cargo", "run", "--quiet", "--locked", "-p", "kokoro-hrtf", "--example",
           "hrtf_holdout", "--", str(path.resolve()), "--elevation-even" if even else "--elevation"]
    lines = subprocess.check_output(cmd, cwd=Path(__file__).resolve().parents[2]).splitlines()
    rows = [json.loads(line) for line in lines]
    rate = rows[0]["rate"]
    held = [r["row"] for r in rows]
    if detail_row is not None and detail_row not in held:
        raise ValueError(f"row {detail_row} was not held out by {cmd[-1]}")
    index = None if detail_row is None else held.index(detail_row)
    prediction = np.array([r["bilinear"] for r in rows]).transpose(0, 2, 1)
    raw = path.read_bytes()
    count, taps, metadata = struct.unpack_from("<III", raw, 8)
    records = np.frombuffer(raw, "<f4", offset=20 + metadata, count=count * (3 + 2 * taps))
    records = records.reshape(count, -1).astype(float)
    ir = records[:, 3:].reshape(count, 2, taps)
    targets = magnitude_targets(records[:, :3], ir, held)
    result = dict(rate=rate, held_out=len(held), detail_row=detail_row, split=cmd[-1])
    reference = ir[held]
    for name, output in chain([("renderer", prediction)], candidates(prediction, rate, *targets)):
        errors = measure(reference, None, rate, output, rate, detail_index=index, bands=True)
        if high:
            errors.update(high_band(reference, output, rate))
        map_worst_rows(errors, held)
        result[name] = errors
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("path", type=Path)
    parser.add_argument("--row", type=int)
    parser.add_argument("--elevation-even", action="store_true", help="hold out even interior rings")
    parser.add_argument("--high-band", action="store_true", help="include 4–16 kHz spectral errors")
    args = parser.parse_args()
    try:
        report = compare(args.path, args.row, even=args.elevation_even, high=args.high_band)
    except ValueError as error:
        parser.error(str(error))
    print(json.dumps(report, indent=2, allow_nan=False))
