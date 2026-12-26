# /// script
# requires-python = ">=3.12"
# dependencies = ["numpy==2.5.5", "soundfile==0.14.0"]
# ///
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Measure short turns and background triggers on Speech Commands v0.02."""

import argparse
import json
import tarfile
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import numpy as np

from interruptions import MANIFEST, microphone, probe
from replay import FRAME_BYTES, asset, build, capture, decode

NAME = "speech_commands_v0.02.tar.gz"
URL = "https://storage.googleapis.com/download.tensorflow.org/data/" + NAME
SHA256 = "af14739ee7dc311471de98f5f9d2c9191b18aedfe957f4a6ff791c709868ff58"
WORDS = {"yes": 419, "no": 405, "stop": 411}
NOISE = {"pink_noise": 12, "white_noise": 12, "running_tap": 12,
         "doing_the_dishes": 19, "exercise_bike": 12}


def clips(path):
    words = {}
    test = None
    with tarfile.open(path, "r|gz") as archive:
        for member in archive:
            if not member.isfile():
                continue
            name = Path(member.name)
            if name.name == "testing_list.txt":
                test = set(archive.extractfile(member).read().decode().splitlines())
            elif name.suffix == ".wav" and name.parent.name in WORDS:
                posix = name.as_posix()
                if test is None or posix in test:
                    words[posix] = archive.extractfile(member).read()
            elif name.parent.name == "_background_noise_" and name.stem in NOISE:
                samples = decode(archive.extractfile(member).read())
                size = 5 * 16_000
                for i in range(0, len(samples) - size + 1, size):
                    yield name.stem, samples[i:i + size].tobytes()
    if test is None:
        raise ValueError("No official test split")
    for name in sorted(test):
        word = name.split("/")[0]
        if word in WORDS:
            yield word, decode(words[name]).tobytes()


def evaluate(program, clip):
    label, pcm = clip
    _, onset, _, _, _ = capture(program, pcm)
    paused, interrupted = probe(program, pcm + bytes((-len(pcm)) % FRAME_BYTES + 50 * FRAME_BYTES))
    return label, int(onset > 0), int(paused > 0), int(interrupted > 0)


def residuals(program, args, rooms, case):
    # Pair each device with a different second from each background. Retain
    # 200 ms of original mic after the first pause, then resume room noise.
    index, row = case
    _, pcm = microphone(args, row)
    paused, _ = probe(program, pcm)
    if not paused:
        raise ValueError("Missing playback pause")
    prefix = pcm[:(paused + 200) * 32]
    results = {}
    for label, windows in rooms.items():
        # Use evenly spaced offsets. Set the RMS on the enclosing five
        # seconds so that transients preserve their relative level.
        block, second = divmod(index * len(windows) * 5 // 24, 5)
        audio = np.frombuffer(windows[block], dtype="<i2").astype(float)
        rms = np.sqrt(np.mean(audio ** 2))
        if not rms:
            raise ValueError("Empty background window")
        audio = audio[second * 16_000:(second + 1) * 16_000]
        for level in (-50, -40, -30):
            signal = audio * (32768 * 10 ** (level / 20) / rms)
            data = np.clip(signal, -32768, 32767).astype("<i2").tobytes()
            _, onset = probe(program, prefix + data)
            results[f"{label}_{level}dBFS"] = int(onset > 0)
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cache", type=Path)
    parser.add_argument("--download", action="store_true")
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--with-echo", action="store_true",
                        help="Use the ICASSP far-end recordings in the same cache for non-silent tail tests.")
    args = parser.parse_args()
    path = asset(args.cache / NAME, URL, SHA256, args.download)
    reports = {}
    samples = list(clips(path))
    counts = Counter(label for label, _ in samples)
    for label, expected in (WORDS | NOISE).items():
        if counts[label] != expected:
            raise ValueError(f"Incomplete cohort for {label}: expected {expected}, got {counts[label]}")
    program = build()
    with ThreadPoolExecutor(max_workers=4) as pool:
        for label, onset, pause, interruption in pool.map(lambda clip: evaluate(program, clip), samples):
            row = reports.setdefault(label, dict(total=0, onset=0, paused=0, interrupted=0))
            row["total"] += 1
            row["onset"] += onset
            row["paused"] += pause
            row["interrupted"] += interruption
        if args.with_echo:
            rooms = {label: [pcm for key, pcm in samples if key == label] for label in NOISE}
            rows = [
                row
                for row in MANIFEST.read_text(encoding="utf-8").splitlines()
                if row.startswith("farend-singletalk\t")
            ]
            if len(rows) != 24:
                raise ValueError("Incomplete echo or noise cohort")
            failures = {}
            for result in pool.map(lambda case: residuals(program, args, rooms, case), enumerate(rows)):
                for key, count in result.items():
                    failures[key] = failures.get(key, 0) + count
            reports["after_echo"] = {"total_per_condition": len(rows), "interruptions": failures}
    print(json.dumps(reports))
    if args.check and args.with_echo and sum(reports["after_echo"]["interruptions"].values()) > 18:
        raise SystemExit("More than 5% false interruptions after the speaker tail")
    if args.check and sum(reports[k]["interrupted"] for k in WORDS) < 0.70 * sum(WORDS.values()):
        raise SystemExit("Short interruption regression")
    for label, expected in (WORDS | NOISE).items():
        row = reports[label]
        if args.check and label in NOISE and (row["onset"] or row["paused"] or row["interrupted"]):
            raise SystemExit(f"Background trigger for {label}")
        if args.check and label in WORDS and (
            row["onset"] < 0.95 * expected
            or row["paused"] < 0.97 * expected
            or row["interrupted"] < 0.45 * expected
        ):
            raise SystemExit(f"Short speech regression for {label}")


if __name__ == "__main__":
    main()
