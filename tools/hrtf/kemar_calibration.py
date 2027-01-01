"""Offline spectral calibration for the symmetric MIT KEMAR normal-pinna bank.

Only the retained MIT measurements, the independent CIPIC 165 reference and
the renderer's predictions are inputs. All directions are listener-space xyz.
"""

import hashlib

import netCDF4
import numpy as np

from compile_sofa import read_sofa, require
from spectral_holdout import minimum_phase

CIPIC_SHA256 = "c8ca069d0a9f401aa4ac97f34933116bf5a8e342b76bbfc3386704fd221c3fb7"


def power(ir, rate):
    """Power in contiguous 100 Hz cells from DC to 8 kHz, half open."""
    spectrum = np.fft.rfft(ir, n=rate // 10)[..., :800]
    return (np.abs(spectrum)**2).reshape(*ir.shape[:2], 80, 10).sum(-1)


def levels(p):
    """Left minus right, in the 1–2, 2–4 and 4–8 kHz bands."""
    bands = np.stack([p[..., i:2*i].sum(-1) for i in (10, 20, 40)], axis=-1)
    return 10 * np.log10(bands[:, 0] / bands[:, 1])


def field_kernel(x, q):
    # Inverse multiquadric on the unit sphere, using chordal distance.
    return (np.maximum(2 - 2*x @ q.T, 0.) + 0.23**2)**-0.5


def read_reference(path):
    with path.open("rb") as file:
        raw = file.read(1_847_387 + 1)
    require(hashlib.sha256(raw).hexdigest() == CIPIC_SHA256,
            f"expected CIPIC subject_165.sofa (SHA-256 {CIPIC_SHA256})")
    with netCDF4.Dataset("subject_165.sofa", memory=raw) as ds:
        q, ir, delay, rate = read_sofa(ds)
        license_text = ds.License
    require(not delay.any(), "unexpected CIPIC delay")
    q = q.astype(float)
    db = 10 * np.log10(power(ir, rate))
    kernel = field_kernel(q, q) + 0.001 * np.eye(len(q))
    weights = np.linalg.solve(kernel, (db - db.mean(0)).reshape(len(q), -1))
    return q, weights.reshape(db.shape), license_text


def basis(points):
    # Small rotations, translations and smooth first/second-order deformations.
    x, y, z = points.T
    features = np.stack([x*x-z*z, 2*x*y, 2*z*y, 2*x*z, y*y-1/3, x, y, z], axis=1)
    axes = np.broadcast_to(np.eye(3), (len(x), 3, 3))
    local = (features[:, :, None, None] * axes[:, None]).reshape(len(x), -1, 3)
    return np.concatenate([np.cross(axes, points[:, None]), axes, local], axis=1)


def warp(points, axes, pose):
    mapped = points + np.einsum("nmk,m->nk", axes, pose)
    norm = np.linalg.norm(mapped, axis=1)
    return mapped / norm[:, None], norm


def register(points, measured, q, weights):
    """Robust Gauss-Newton fit of one ear on the 0.5–4 kHz envelope."""
    # Removing the mean per frequency eliminates direction-independent EQ.
    w = weights[:, 5:40]
    target = measured[:, 5:40]
    axes = basis(points)
    size = axes.shape[1]
    pose = np.zeros(size)
    penalty = np.array([20.**2]*6 + [60.**2]*(size-6)) * w.shape[1] / 2
    derivative = (q[:, :, None] * w[:, None]).reshape(len(q), -1)
    for _ in range(13):
        mapped, norm = warp(points, axes, pose)
        kernel = field_kernel(mapped, q)
        error = target - kernel @ w
        gradient = ((kernel**3) @ derivative).reshape(len(mapped), 3, -1)
        tangent = (np.eye(3) - mapped[:, :, None] * mapped[:, None]) / norm[:, None, None]
        jacobian = axes @ (tangent @ gradient)
        jacobian -= jacobian.mean(0)
        residual = (error - error.mean(0)).ravel()
        design = jacobian.transpose(0, 2, 1).reshape(-1, size)
        # Downweight deep, narrow spectral nulls. Penalize local distortion
        # more strongly than a rigid offset between the two measurement rigs.
        weighted = design.T / np.sqrt(1 + (residual / 2.5)**2)
        step = np.linalg.solve(weighted @ design + np.diag(penalty),
                               weighted @ residual - penalty * pose)
        pose += 0.95 * step.clip(-0.04, 0.04)
        if np.linalg.norm(step) < 1e-4:
            break
    return pose


def prior(reference, points, measured, queries):
    q, weights, _ = reference
    directions = np.vstack([points, queries])
    # MIT normal pinna is symmetric. Fit each CIPIC ear separately, then
    # average the two estimates after reflecting the contralateral direction.
    both = np.vstack([directions, directions * [-1, 1, 1]])
    train = np.vstack([points, points * [-1, 1, 1]])
    db = 10 * np.log10(measured)
    estimates = []
    for ear in (0, 1):
        target = np.vstack([db[:, ear], db[:, 1-ear]])
        pose = register(train, target, q, weights[:, ear])
        mapped, _ = warp(both, basis(both), pose)
        result = field_kernel(mapped, q) @ weights[:, ear]
        left, right = np.split(result, 2)
        estimates.append(np.stack([left, right] if ear == 0 else [right, left], axis=1))
    estimate = np.mean(estimates, axis=0)
    estimate += (db - estimate[:len(points)]).mean(0)
    cue = levels(10**(estimate / 10))
    return cue[:len(points)], cue[len(points):]


def interpolate(points, queries, values, scale, damping):
    def kernel(x):
        delta = (x[:, None] - points[None]) / scale
        return (1 + np.sum(delta**2, axis=-1))**-0.5

    weights = np.linalg.solve(kernel(points) + damping * np.eye(len(points)), values)
    return kernel(queries) @ weights


def estimate(points, queries, actual, train, prediction):
    prediction = prediction.copy()
    residual = actual - train
    # The midband head shadow changes fastest along the interaural axis.
    prediction[:, :2] += interpolate(points, queries, residual[:, :2], [.2, .6, .6], .1)
    prediction[:, 2] += interpolate(points, queries, residual[:, 2], .45, .01)
    smooth = interpolate(points, queries, actual[:, 0], [.25, .6, .6], .001)
    prediction[:, 0] = (prediction[:, 0] + smooth) / 2
    return prediction


def elevation(points):
    return np.rad2deg(np.arctan2(points[:, 1], np.hypot(points[:, 0], points[:, 2]))).round(3)


def supports(points, queries):
    """Group queries with the same uniformly spaced support, retaining both boundaries."""
    heights = elevation(points)
    rings = np.unique(heights)
    upper = np.searchsorted(rings, elevation(queries))
    groups = {}
    for index in np.unique(upper):
        span = rings[index] - rings[index-1]
        # The local step sets the resolution for spatial residuals. Off-step
        # measurements still contribute to registration on the complete grid.
        phase = (heights - rings[index]) / span
        on_grid = np.abs(phase - np.rint(phase)) < 1e-4
        mask = on_grid | (heights == rings[0]) | (heights == rings[-1])
        groups.setdefault(mask.tobytes(), []).append(index)
    for key, indices in groups.items():
        yield np.frombuffer(key, dtype=bool), np.isin(upper, indices)


def correction(reference, points, ir, queries, baseline, rate):
    measured = power(ir, rate)
    actual = levels(measured)
    train, query = prior(reference, points, measured, queries)
    prediction = np.empty_like(query)
    for keep, group in supports(points, queries):
        p, q = points[keep], queries[group]
        pred = estimate(p, q, actual[keep], train[keep], query[group])
        if not keep.all():
            # For a gap in a finer grid, balance the full registration with
            # one at the gap's own resolution. Do not count denser regions twice.
            local = prior(reference, p, measured[keep], q)
            pred = (pred + estimate(p, q, actual[keep], *local)) / 2
        prediction[group] = pred
    current = levels(power(baseline, rate))
    delta = prediction - current
    delta[:, 1] *= .7
    # Angular registration of fine notches is least reliable close to the ears.
    lateral = np.linalg.norm(queries[:, 1:], axis=1)
    delta[:, 2] *= .5 * np.clip(lateral / .5, .25, 1.)
    limit = np.array([2., 2., 4/3])
    return delta.clip(-limit, limit)


def treble_envelope(points, ir, queries, baseline, rate):
    """Per-ear log-magnitude correction from the retained MIT directions only."""
    def magnitude_db(spectrum):
        return 20 * np.log10(np.maximum(np.abs(spectrum), 1e-6))

    measured = magnitude_db(np.fft.rfft(ir, n=1024))
    spectrum = np.fft.rfft(baseline, n=1024)
    # Preserve direction-independent coloration. Predict only deviations
    # from each ear's average and never copy a CIPIC high-frequency notch.
    mean = measured.mean(0)
    target = interpolate(points, queries, (measured - mean).reshape(len(ir), -1), .15, .001)
    error = target.reshape(len(queries), 2, -1) + mean - magnitude_db(spectrum)

    # Smooth across frequency with a 300 Hz Gaussian. Its Fourier dual is
    # a symmetric real cepstral window, with quefrency measured in seconds.
    seconds = np.fft.fftfreq(1024, rate / 1024)
    window = np.exp(-.5 * (2 * np.pi * 300 * seconds)**2)
    envelope = np.fft.rfft(np.fft.irfft(error) * window).real
    hz = np.fft.rfftfreq(1024, 1/rate)

    def ramp(lo, hi):
        return .5 - .5 * np.cos(np.pi * np.clip((hz - lo) / (hi - lo), 0., 1.))

    # Be more conservative in the 4-8 kHz band shared with the ILD fit.
    cross = ramp(7800, 9300)
    weight = (ramp(3500, 4600) - cross) / 3 + (cross - ramp(15200, 17800)) * (2/3)
    db = envelope.clip(-8., 8.) * weight

    # Filling a deep notch is risky when the phase is uncertain. Limit
    # the *additional* 4–16 kHz power from this envelope to +0.5 dB per
    # ear, before the independent ILD fit. Log total power is convex in
    # the gain scale, so scaling the full curve this way cannot overshoot.
    band = (hz >= 4000) & (hz < 16000)
    original = np.abs(spectrum[..., band])**2
    boosted = (original * 10**(db[..., band]/10)).sum(-1)
    energy = original.sum(-1)
    ratio = np.divide(boosted, energy, out=np.ones_like(energy), where=energy > 0.)
    increase = 10 * np.log10(ratio)
    return db * (.5 / np.maximum(.5, increase))[..., None]


def equalize(ir, rate, delta, *, envelope=None, minimum=False):
    """Overlay the reciprocal ILD fit on the fixed per-ear spectral envelope."""
    freq = np.fft.rfftfreq(1024, 1/rate)

    def rise(hz):
        t = np.clip((freq/hz - 1) / .8 + .5, 0., 1.)
        return .5 - .5*np.cos(np.pi*t)

    windows = np.stack([rise(k) - rise(2*k) for k in (1000, 2000, 4000)])
    spectrum = np.fft.rfft(ir, n=1024)
    target = levels(power(ir, rate)) + delta
    gains = delta.copy()
    # Account for overlapping crossovers and the final 256-tap crop.
    for _ in range(4):
        curve = gains.clip(-4., 4.) @ windows
        db = curve[:, None] * np.array([[.5], [-.5]])
        if envelope is not None:
            db += envelope
        factor = 10**(db / 20)
        if minimum:
            factor = minimum_phase(factor)
        out = np.fft.irfft(spectrum * factor)[..., :ir.shape[-1]]
        gains += target - levels(power(out, rate))
    require(np.isfinite(out).all(), "non-finite calibrated response")
    return out.astype("<f4")
