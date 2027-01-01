"""Build optional denser KEMAR banks using a local CIPIC 165 reference."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess
import tempfile

import numpy as np

from compile_sofa import MAX_DIRECTIONS, encode_bank, require
from kemar_calibration import (CIPIC_SHA256, correction, elevation, equalize, read_reference,
                               treble_envelope)

ROOT = Path(__file__).resolve().parents[2]
MIT = Path(__file__).resolve().parent / "fixtures/mit"
EXAMPLES = ROOT / os.getenv("CARGO_TARGET_DIR", "target") / "release/examples"
MIT_SHA256 = {
    44100: "c3222668130e18ee027b11b8fd989a5887f6ae5b3bc99b241f24836ec6c2c6a0",
    48000: "bb859a8645dfa4caad20502a76d27e14ced889ffafbc1a1f96eea04af55920f7",
}


def original(rate):
    path = MIT / f"kemar-{rate}.khrtf"
    raw = path.read_bytes()
    require(hashlib.sha256(raw).hexdigest() == MIT_SHA256[rate],
            "calibration requires the shipped MIT KEMAR normal-pinna bank")
    count, taps, size = struct.unpack_from("<III", raw, 8)
    info = json.loads(raw[20:20+size])
    data = np.frombuffer(raw[20+size:-4], "<f4").reshape(count, -1)
    return path, info, data[:, :3], data[:, 3:].reshape(count, 2, taps)


def sample(bank, directions, bilinear=True):
    command = [EXAMPLES / "sample_hrtf", bank]
    if bilinear:
        command.append("--bilinear")
    lines = "".join(json.dumps(x) + "\n" for x in directions.tolist())
    result = subprocess.check_output(command, text=True, input=lines)
    return np.array([json.loads(row) for row in result.splitlines()],
                    dtype="<f4").transpose(0, 2, 1)


def unit_vectors(points):
    # Match the f32 normalization used by HrirBank before these vectors
    # double as positions at the 1 m attenuation boundary in check_hrtf.
    return points * (np.float32(1) / np.linalg.norm(points, axis=1))[:, None]


def midpoints(points):
    """Use the denser adjacent count, including at the pole."""
    levels, counts = np.unique(elevation(points.astype(float)), return_counts=True)
    density = np.maximum(counts[:-1], counts[1:])
    # With space left in a sparse bank, reduce the second interpolation in
    # azimuth. Use the same subdivision on all rings to avoid a density seam.
    if len(points) + 2 * density.sum() <= MAX_DIRECTIONS:
        density *= 2
    rings = []
    for angle, n in zip(np.deg2rad((levels[:-1] + levels[1:]) / 2), density):
        az = np.arange(n) * (2 * np.pi / n)
        rings.append(np.column_stack([np.cos(angle) * np.sin(az),
                                      np.full(n, np.sin(angle)),
                                      -np.cos(angle) * np.cos(az)]))
    return unit_vectors(np.vstack(rings).astype("<f4"))


def refine(reference, points, ir, queries, baseline, rate, *, minimum=False, ild_only=False):
    """Calibrate only missing elevation rings. Never replace a measured ring."""
    points, queries = points.astype(float), queries.astype(float)
    rings = np.unique(elevation(points))
    y = elevation(queries)
    upper = np.searchsorted(rings, y)
    require(((y >= rings[0]) & (y <= rings[-1])).all(), "query outside elevation range")
    missing = y != rings[upper]
    output = baseline.copy()
    if missing.any():
        lo, hi = rings[upper[missing]-1], rings[upper[missing]]
        # Interpolation curvature error scales with the product of distances
        # from the two endpoints. The full 10-degree grid gets 1/4 strength.
        strength = np.clip((y[missing]-lo) * (hi-y[missing]) / 100., 0., 1.)
        base = baseline[missing].astype(float)
        measured = ir.astype(float)
        delta = correction(reference, points, measured, queries[missing], base, rate)
        envelope = None
        if not ild_only:
            envelope = treble_envelope(points, measured, queries[missing], base, rate)
            envelope *= strength[:, None, None]
        output[missing] = equalize(base, rate, delta * strength[:, None],
                                    envelope=envelope, minimum=minimum)
    return output


def publish(path, info, points, ir, queries, computed):
    """Validate the actual packed bank, including every retained sample."""
    derived = dict(info, source=info["source"] + " + CIPIC 165 calibrated interpolation",
                   measured_directions=len(points), interpolated_directions=len(queries),
                   reference_sha256=CIPIC_SHA256)
    xyz = np.vstack([points, queries])
    samples = np.vstack([ir, computed])
    path.write_bytes(encode_bank(xyz, samples, derived))
    rendered = sample(path, xyz)
    require(np.array_equal(rendered, samples), "round-trip changed an impulse response")


def package(source, destination):
    require(not destination.exists() and not destination.is_symlink(),
            f"output already exists: {destination}")
    reference = read_reference(source)
    notice = (MIT / "THIRD_PARTY_NOTICES.txt").read_text(encoding="utf-8")
    notice += "\n" + Path(__file__).with_name("CIPIC_NOTICE.txt").read_text(encoding="utf-8")
    notice += "\n" + reference[2] + "\n"
    destination.parent.mkdir(parents=True, exist_ok=True)
    reports = {}
    with tempfile.TemporaryDirectory(dir=destination.parent) as tmp:
        bundle = Path(tmp) / "bundle"
        bundle.mkdir()
        (bundle / "THIRD_PARTY_NOTICES.txt").write_text(notice, encoding="utf-8")
        for rate in MIT_SHA256:
            bank, info, points, ir = original(rate)
            queries = midpoints(points)
            base = sample(bank, queries)
            computed = refine(reference, points, ir, queries, base, rate)
            out = bundle / f"kemar-refined-{rate}.khrtf"
            info["license"] += "\n" + notice
            publish(out, info, points, ir, queries, computed)
            reports[out.name] = dict(measured=len(ir), interpolated=len(queries),
                                     sha256=hashlib.sha256(out.read_bytes()).hexdigest())
        bundle.rename(destination)
    return reports


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="local CIPIC subject_165.sofa")
    parser.add_argument("destination", type=Path, help="new output directory")
    args = parser.parse_args()
    try:
        print(json.dumps(package(args.source, args.destination), indent=2))
    except (OSError, ValueError, RuntimeError, subprocess.CalledProcessError) as error:
        parser.error(str(error))
