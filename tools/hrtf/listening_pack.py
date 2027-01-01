"""Render an anonymous local headphone comparison with the built-in Viking T bank."""
import argparse
import csv
from pathlib import Path
import random
import shutil
import subprocess
import sys
import wave

ROOT = Path(__file__).resolve().parents[2]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--rate", choices=(44100, 48000), type=int, default=48000)
    parser.add_argument("--renderer", type=Path, default=ROOT / "target/release/examples" /
                        ("hrtf_turn.exe" if sys.platform == "win32" else "hrtf_turn"))
    args = parser.parse_args()
    bank = ROOT / "crates/kokoro-hrtf"
    variants = [
        ("parametric", ["--parametric"]), ("nearest", ["--nearest"]),
        ("bilinear", []), ("bilinear low", ["--low"]), ("bilinear medium", ["--medium"]),
    ]
    random.SystemRandom().shuffle(variants)
    pack = args.directory / "listen"
    args.directory.mkdir(parents=True)
    pack.mkdir()
    shutil.copyfile(bank / "THIRD_PARTY_NOTICES.txt", pack / "THIRD_PARTY_NOTICES.txt")
    with (args.directory / "key.csv").open("x", newline="", encoding="utf-8") as key, \
         (pack / "ratings.csv").open("x", newline="", encoding="utf-8-sig") as sheet:
        scores = csv.writer(sheet)
        mapping = csv.writer(key)
        scores.writerow(["片段", "水平连续性", "前后混淆", "仰角", "换边点击", "外化感", "音色", "备注"])
        for letter, (name, flags) in zip("ABCDE", variants):
            path = pack / (letter + ".wav")
            result = subprocess.run([args.renderer, bank / f"assets/viking-t-{args.rate}.khrtf",
                                     path, "--match-rms", *flags], check=True, stdout=subprocess.PIPE)
            with wave.open(str(path)) as audio:
                if (audio.getnchannels(), audio.getframerate(), audio.getnframes()) != (2, args.rate, args.rate * 6):
                    raise ValueError("Unexpected WAV format or duration")
            mapping.writerow([letter, name])
            scores.writerow([letter] + [""] * 7)
            (args.directory / (letter + ".log")).write_bytes(result.stdout)
    (pack / "说明.txt").write_text(
        "佩戴耳机，从低音量开始。各片段为同一宽带噪声，整段双声道 RMS 匹配至 −32 dBFS。"
        "前两秒水平旋转，中间两秒改变仰角，最后两秒左右换边。请先独立填写 ratings.csv，再查看上级目录 key.csv。"
        "部分片段使用 Viking v2 T 测量数据进行滤波和电平匹配，来源和授权见 THIRD_PARTY_NOTICES.txt。\n",
        encoding="utf-8")


if __name__ == "__main__":
    main()
