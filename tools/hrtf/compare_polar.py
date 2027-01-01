"""Compare two Rust holdout executables on late polar responses and control banks."""

import argparse
import hashlib
import json
from pathlib import Path
import subprocess

import numpy as np

from metrics import _cues, compare_holdout, matched_rows

ROOT = Path(__file__).resolve().parents[2]


def cases(data, rate, subjects=None):
    if subjects:
        for subject in subjects:
            bank = data / f"pp{subject}-{rate}.khrtf"
            for flags in (["--elevation"], ["--elevation-even"], []):
                yield f"pp{subject}", bank, flags
        return
    regular = {
        **{f"pp{i}": data / "hutubs14" / f"pp{i}-{rate}.khrtf" for i in range(1, 6)},
        "mit": ROOT / f"tools/hrtf/fixtures/mit/kemar-{rate}.khrtf",
        "viking": ROOT / f"crates/kokoro-hrtf/assets/viking-t-{rate}.khrtf",
        **{f"nh{i}": data / f"nh{i}-{rate}.khrtf" for i in (2, 4, 5, 8)},
    }
    for name, bank in regular.items():
        for flag in ("--elevation", "--elevation-even", ""):
            yield name, bank, [flag] if flag else []
    for name in ("cipic", "cip8"):
        for fold in range(5):
            yield name, data / f"{name}-{rate}.khrtf", [f"--scattered={fold}", "--spherical"]


def score(rows):
    result = compare_holdout(rows, high=True, bands=True)["bilinear"]
    rate = rows[0]["rate"]
    ref, out = (_cues(np.array([r[k] for r in rows]).transpose(0, 2, 1), rate, None)[0]
                for k in ("reference", "bilinear"))
    if result["itd_abs_error_us"]["excluded"]:
        raise ValueError("incomplete low-band timing data")
    result["above_100_us"] = int((abs(ref - out) > 100).sum())
    result["rows"] = {row["row"]: dict(itd=[int(ref[i]), int(out[i])],
                                      ild=compare_holdout([row], bands=True)["bilinear"]
                                      ["ild_abs_error_db"]["maximum"])
                      for i, row in enumerate(rows) if row["row"] in (414, 434)}
    return result


def compare(before, after, bank, flags, *, score_unchanged=False):
    old, new = (subprocess.check_output([exe, bank, *flags]) for exe in (before, after))
    count = len(old.splitlines())
    result = dict(count=count, changed=[], same_bytes=old == new,
                  sha256=[hashlib.sha256(b).hexdigest() for b in (old, new)])
    if old != new or score_unchanged:
        a, b = ([json.loads(line) for line in buf.splitlines()] for buf in (old, new))
        if len(b) != count or matched_rows(a, b) != a:
            raise ValueError("reference rows or order changed")
        result["changed"] = [x["row"] for x, y in zip(a, b) if x != y]
        if old != new and "--spherical" in flags:
            raise ValueError("unexpected change in spherical mode")
        result.update(before=score(a), after=score(b))
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("before", "after", "data"):
        parser.add_argument(name, type=Path)
    parser.add_argument("--subjects", nargs="+", type=int, metavar="ID",
                        help="only run HUTUBS pp<ID>-<rate>.khrtf files directly under data")
    args = parser.parse_args()
    for rate in (44100, 48000):
        for name, bank, flags in cases(args.data, rate, args.subjects):
            result = compare(args.before, args.after, bank, flags,
                             score_unchanged=bool(args.subjects) and flags == ["--elevation"])
            print(json.dumps(dict(name=name, rate=rate, flags=flags, **result)), flush=True)
