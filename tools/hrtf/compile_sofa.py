"""Compile a single-radius SimpleFreeFieldHRIR SOFA file for kokoro-hrtf."""

import argparse
import json
import math
from pathlib import Path
import struct
import tempfile
import zlib

import netCDF4
import numpy as np

from metrics import measure

MAX_DIRECTIONS = 2048
MAX_TAPS = 256
MAX_INPUT_TAPS = 4096


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def attribute(obj, key):
    value = getattr(obj, key, "")
    require(isinstance(value, str), f"{key}: expected a text attribute")
    return value.strip()


def values(ds, name, *shapes):
    var = ds.variables.get(name)
    require(var is not None, f"missing {name}")
    require(any(var.dimensions == tuple(shape) for shape in shapes),
            f"{name}: unsupported dimensions {var.dimensions}")
    require(np.dtype(var.dtype).kind in "fiu", f"{name}: expected numeric data")
    data = var[:]
    require(not np.ma.is_masked(data), f"{name}: missing values")
    data = np.asarray(data, dtype=np.float64)
    require(np.isfinite(data).all(), f"{name}: non-finite values")
    return data


def units(var):
    return tuple(u.strip().lower() for u in attribute(var, "Units").split(","))


def cartesian(ds, name, *shapes):
    data = values(ds, name, *shapes)
    var = ds[name]
    require(attribute(var, "Type").lower() == "cartesian"
            and units(var) in (("metre",), ("meter",)),
            f"{name}: expected cartesian coordinates in metres")
    return data


def directions(ds):
    pos = values(ds, "SourcePosition", "MC")
    var = ds["SourcePosition"]
    if attribute(var, "Type").lower() == "spherical":
        require(units(var) in (("degree", "degree", "metre"), ("degree", "degree", "meter")),
                "SourcePosition: expected degree, degree, metre")
        azimuth, elevation, radius = pos.T
        require((np.abs(elevation) <= 90).all(), "SourcePosition: invalid elevation")
        az, el = np.deg2rad([azimuth, elevation])
        x, y, z = np.cos(el) * np.cos(az), np.cos(el) * np.sin(az), np.sin(el)
    else:
        xyz = cartesian(ds, "SourcePosition", "MC")
        radius = np.linalg.norm(xyz, axis=1)
        x, y, z = (xyz / np.maximum(radius[:, None], 1e-12)).T
    require(np.isfinite(radius).all() and radius.min() > 1e-6
            and np.allclose(radius, radius[0], atol=1e-6, rtol=1e-5),
            "SourcePosition: expected a single positive measurement radius")
    points = np.column_stack((-y, z, -x)).astype("<f4")
    # Match HrirBank's angular uniqueness check before publishing a file.
    points /= np.linalg.norm(points, axis=1, keepdims=True)
    for i, point in enumerate(points):
        duplicate = np.flatnonzero(points[:i] @ point >= 1 - 1e-6)
        require(not duplicate.size, f"SourcePosition: duplicate direction at row {i}")
    return points


def read_sofa(ds):
    for key, expected in (("Conventions", "SOFA"), ("SOFAConventions", "SimpleFreeFieldHRIR"),
                          ("DataType", "FIR"), ("RoomType", "free field")):
        require(attribute(ds, key) == expected, f"expected {key}={expected}")
    require(attribute(ds, "SOFAConventionsVersion") in ("1.0", "1.1", "1.2"),
            "expected SimpleFreeFieldHRIR version 1.0, 1.1 or 1.2")
    dims = {k: len(v) for k, v in ds.dimensions.items()}
    for name, limit in (("M", MAX_DIRECTIONS), ("N", MAX_INPUT_TAPS)):
        require(1 <= dims.get(name, 0) <= limit, f"expected 1..{limit} for {name}")
    for name, size in (("C", 3), ("E", 1), ("R", 2), ("I", 1)):
        require(dims.get(name) == size, f"expected {name}={size}")

    for name, expected in (("ListenerPosition", [0, 0, 0]), ("ListenerView", [1, 0, 0]),
                           ("ListenerUp", [0, 0, 1])):
        # ListenerUp inherits ListenerView's coordinate system in SOFA.
        reader = values if name == "ListenerUp" else cartesian
        require(np.allclose(reader(ds, name, "IC", "MC"), expected, atol=1e-7),
                f"{name}: only the default listener pose is supported")
    require(np.allclose(cartesian(ds, "EmitterPosition", "ECI", "ECM"), 0),
            "EmitterPosition: expected a centered emitter")
    lateral = cartesian(ds, "ReceiverPosition", "RCI")[:, 1, 0]
    require(lateral.min() < 0 < lateral.max(), "ReceiverPosition: ambiguous ear order")
    ears = np.argsort(-lateral)  # +Y is the listener's left ear.
    points = directions(ds)
    rates = values(ds, "Data.SamplingRate", "I", "M")
    require(units(ds["Data.SamplingRate"]) == ("hertz",)
            and (rates == rates[0]).all() and 0 < rates[0] <= 384000 and rates[0].is_integer(),
            "Data.SamplingRate: expected a constant integer rate in hertz")
    delay = values(ds, "Data.Delay", "IR", "MR")[:, ears]
    require(not hasattr(ds["Data.Delay"], "Units") or units(ds["Data.Delay"]) in
            (("sample",), ("samples",)), "Data.Delay: expected samples")
    require((delay >= 0).all(), "Data.Delay: negative delays are unsupported")
    ir = values(ds, "Data.IR", "MRN")[:, ears, :]
    return points, ir, np.broadcast_to(delay, ir.shape[:2]), int(rates[0])


def kernel(length, ratio, delay, guard):
    """Distribute each input tap over output samples with a Blackman-windowed sinc."""
    centers = (np.arange(length) + delay) * ratio + guard
    bins = np.floor(centers).astype(int)[:, None] + np.arange(-guard, guard + 1)
    delta = bins - centers[:, None]
    phase = np.pi * delta / guard
    window = 0.42 + 0.5 * np.cos(phase) + 0.08 * np.cos(2 * phase)
    weights = np.sinc(delta / max(1.0, ratio)) * window
    weights[np.abs(delta) >= guard] = 0
    # Preserve the DC gain of the impulse response at any output sample rate.
    weights /= weights.sum(axis=1, keepdims=True)
    return bins.ravel(), weights


def process(ir, delays, ratio, max_tail_loss, normalize_l1):
    require(0.125 <= ratio <= 8, "sample rate ratio must be between 1/8 and 8")
    require(0 <= max_tail_loss < 1, "max-tail-loss must be a fraction in [0, 1)")
    filtered = ratio != 1 or (delays != np.floor(delays)).any()
    guard = math.ceil(24 * max(1.0, ratio)) if filtered else 0
    require(delays.max() * ratio + guard < MAX_TAPS,
            "Data.Delay plus filter delay exceeds the FIR budget")
    length = ir.shape[-1]
    taps = min(MAX_TAPS, math.ceil((length - 1 + delays.max()) * ratio) + 1 + 2 * guard)
    out = np.zeros((*ir.shape[:2], taps))
    worst, previous = (0.0, 0, 0), None
    for i, ear in np.ndindex(ir.shape[:2]):
        samples, delay = ir[i, ear], delays[i, ear]
        if filtered:
            if delay != previous:
                bins, weights = kernel(length, ratio, delay, guard)
                previous = delay
            response = np.bincount(bins, weights=(samples[:, None] * weights).ravel())
        else:
            response = np.pad(samples, (int(delay), 0))
        total = response @ response
        require(np.isfinite(total), f"Data.IR: energy overflow at row {i}")
        if total > 0:
            tail = response[taps:]
            worst = max(worst, (float((tail @ tail) / total), i, ear))
        out[i, ear, :min(taps, len(response))] = response[:taps]
    loss, row, ear = worst
    require(loss <= max_tail_loss,
            f"tail energy loss {loss:.8%} at row {row}, {('left', 'right')[ear]} ear "
            f"exceeds --max-tail-loss {max_tail_loss:.8%} ({MAX_TAPS} taps)")
    peak_l1 = np.abs(out).sum(axis=2).max()
    require(peak_l1 > 0, "Data.IR: silent bank")
    gain = 1.0
    if normalize_l1 is not None:
        require(0 < normalize_l1 < 16, "normalize-l1 must be in (0, 16)")
        gain = float(normalize_l1 / peak_l1)
        out *= gain
    # Accumulate in f32 in tap order, just like the runtime.
    out = out.astype("<f4")
    norms = np.cumsum(np.abs(out), axis=2)[:, :, -1]
    require((norms <= 16).all(), "Data.IR: ear L1 exceeds 16, consider --normalize-l1")
    require((norms.sum(axis=1) > 0).all(), "Data.IR: silent direction")
    return out, guard, gain, loss


def compile_bank(path, *, rate=None, max_tail_loss=0.0, normalize_l1=None, metrics=False):
    with netCDF4.Dataset(str(path.resolve()), "r") as ds:
        points, ir, delays, source_rate = read_sofa(ds)
        names = [attribute(ds, key) for key in ("DatabaseName", "ListenerShortName")]
        source = " / ".join(filter(None, names)) or path.name
        license_text = attribute(ds, "License") or "License unspecified"
    rate = source_rate if rate is None else rate
    require(isinstance(rate, int) and 0 < rate <= 384000, "invalid output sample rate")
    out, guard, gain, loss = process(ir, delays, rate / source_rate, max_tail_loss, normalize_l1)
    info = dict(source=source, license=license_text, source_rate=source_rate,
                sample_rate=rate, filter_delay_frames=guard, gain=gain,
                max_tail_energy_fraction=loss)
    payload = encode_bank(points, out, info)
    report = dict(info, directions=len(points), taps=out.shape[-1])
    if metrics:
        report.update(measure(ir, delays, source_rate, out, rate))
    return payload, report


def encode_bank(points, out, info):
    """Pack prepared directions and stereo FIRs without any further scaling."""
    count, ears, taps = out.shape
    require(1 <= count <= MAX_DIRECTIONS and 1 <= taps <= MAX_TAPS and ears == 2
            and points.shape == (count, 3), "invalid KHRF dimensions")
    metadata = json.dumps(info, sort_keys=True, allow_nan=False).encode()
    require(len(metadata) <= 16384, "source and license metadata exceed 16 KiB")
    header = struct.pack("<4sHHIII", b"KHRF", 1, 0, count, taps, len(metadata))
    records = np.column_stack((points, out.reshape(count, -1))).astype("<f4")
    payload = header + metadata + records.tobytes()
    return payload + struct.pack("<I", zlib.crc32(payload))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("input", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--rate", type=int, help="output rate in Hz (default: source rate)")
    parser.add_argument("--max-tail-loss", type=float, default=0.0,
                        help="allowed fraction of each ear's energy beyond 256 taps (default: 0)")
    parser.add_argument("--normalize-l1", type=float, help="scale entire bank to this peak ear L1")
    parser.add_argument("--measure", action="store_true", help="report static ITD and ILD errors")
    args = parser.parse_args()
    try:
        require(args.input.resolve() != args.output.resolve(), "input and output must differ")
        data, report = compile_bank(args.input, rate=args.rate, max_tail_loss=args.max_tail_loss,
                                    normalize_l1=args.normalize_l1, metrics=args.measure)
        # Never leave a partial bank in place of a working file on a failed write.
        with tempfile.TemporaryDirectory(dir=args.output.parent) as staging:
            staged = Path(staging) / "bank"
            staged.write_bytes(data)
            staged.replace(args.output)
        print(json.dumps(report, indent=2, ensure_ascii=False))
    except (OSError, ValueError, RuntimeError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
