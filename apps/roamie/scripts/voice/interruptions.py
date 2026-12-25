# /// script
# requires-python = ">=3.12"
# dependencies = ["numpy==2.5.5", "soundfile==0.14.0"]
# ///
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""No-AEC interruption stress cases from Microsoft AEC Challenge ICASSP 2022."""

import argparse
import json
import subprocess
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from replay import FRAME_BYTES, asset, build

REVISION = "8f861f0f8ffca26a3d1d16f17f2594ea89abe7ac"
SOURCE = ("https://media.githubusercontent.com/media/microsoft/AEC-Challenge/"
          f"{REVISION}/datasets/test_set_icassp2022/")
MANIFEST = Path(__file__).with_name("aec.tsv")
TAILS = (0, 40, 80, 120, 160, 200)


def probe(program, audio, tail=None):
    cmd = [program, "--interrupt"]
    if tail is not None:
        cmd.append(str(tail))
    output = subprocess.run(cmd, input=audio, capture_output=True, check=True, timeout=90)
    paused, entered = map(int, output.stdout.split())
    return paused, entered


def microphone(args, row):
    group, name, digest = row.split("\t")
    path = asset(args.cache / name, SOURCE + group + "/" + name, digest, args.download)
    pcm = subprocess.run(["ffmpeg", "-loglevel", "error", "-i", path, "-ac", "1",
                          "-ar", "16000", "-f", "s16le", "-"],
                         capture_output=True, check=True, timeout=60).stdout
    if not pcm:
        raise ValueError("Empty input")
    pcm += bytes((-len(pcm)) % FRAME_BYTES + 100 * FRAME_BYTES)
    return group, pcm


def evaluate(program, args, row):
    group, pcm = microphone(args, row)
    paused, takeover = probe(program, pcm)
    results = {"paused": paused > 0, "unmodified_onset": takeover > 0}
    if group == "farend-singletalk":
        for ms in TAILS:
            results[f"false_onset_{ms}ms"] = probe(program, pcm, ms)[1] > 0
    return group, results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cache", type=Path)
    parser.add_argument("--download", action="store_true")
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    program = build()
    rows = MANIFEST.read_text(encoding="utf-8").splitlines()
    reports = {}
    with ThreadPoolExecutor(max_workers=4) as pool:
        for group, results in pool.map(lambda row: evaluate(program, args, row), rows):
            report = reports.setdefault(group, {"total": 0})
            report["total"] += 1
            for key, flag in results.items():
                report[key] = report.get(key, 0) + int(flag)
    print(json.dumps(reports))
    for group in ("farend-singletalk", "nearend-singletalk", "doubletalk"):
        if reports[group]["total"] != 24:
            raise ValueError("Incomplete interruption cohort")
    if args.check:
        far = reports["farend-singletalk"]
        if (far["paused"] != 24 or any(far[f"false_onset_{ms}ms"] for ms in TAILS)
                or reports["nearend-singletalk"]["unmodified_onset"] != 24):
            raise SystemExit("Interruption regression")


if __name__ == "__main__":
    main()
