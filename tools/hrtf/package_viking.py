"""Build a local two-rate Viking v2 T bundle from the original SOFA file."""

import argparse
import hashlib
import json
from pathlib import Path
import tempfile

from compile_sofa import compile_bank, require


SOURCE_SHA256 = "e530753ca4789812e413ee0af37f81913d71891a6d9b863b4a8df42a3b3af656"
SOURCE_BYTES = 2_821_765
NOTICE_NAME = "VIKING_NOTICE.txt"
NOTICE = Path(__file__).resolve().parents[2] / "crates/kokoro-hrtf/THIRD_PARTY_NOTICES.txt"


def package(source, destination):
    require(not destination.exists() and not destination.is_symlink(),
            f"output already exists: {destination}")
    with source.open("rb") as f:
        data = f.read(SOURCE_BYTES + 1)
    require(hashlib.sha256(data).hexdigest() == SOURCE_SHA256,
            f"expected Viking v2 subj_T.sofa (SHA-256 {SOURCE_SHA256})")

    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=destination.parent) as tmp:
        # Both compiler passes must see the exact bytes verified above.
        snapshot = Path(tmp) / "subj_T.sofa"
        snapshot.write_bytes(data)
        bundle = Path(tmp) / "bundle"
        bundle.mkdir()
        (bundle / NOTICE_NAME).write_bytes(NOTICE.read_bytes())
        reports = {}
        for rate in (44100, 48000):
            payload, report = compile_bank(snapshot, rate=rate, normalize_l1=12, metrics=True)
            name = f"viking-t-{rate}.khrtf"
            (bundle / name).write_bytes(payload)
            reports[name] = dict(report, sha256=hashlib.sha256(payload).hexdigest())
        bundle.rename(destination)
    return dict(source_sha256=SOURCE_SHA256, notice=NOTICE_NAME, banks=reports)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="local Viking v2 subj_T.sofa")
    parser.add_argument("destination", type=Path, help="new output directory")
    args = parser.parse_args()
    try:
        report = package(args.source, args.destination)
    except (OSError, ValueError, RuntimeError) as error:
        parser.error(str(error))
    print(json.dumps(report, indent=2, ensure_ascii=False, allow_nan=False))


if __name__ == "__main__":
    main()
