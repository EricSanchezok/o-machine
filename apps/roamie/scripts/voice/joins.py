# /// script
# requires-python = ">=3.12"
# dependencies = ["numpy==2.5.5", "soundfile==0.14.0", "opencc-python-reimplemented==0.1.7", "rapidfuzz==3.14.3"]
# ///
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Check post-endpoint WAV boundaries on local composites of FLEURS Mandarin dev (CC BY 4.0)."""

import argparse
import io
import json
import re
import struct
import subprocess
import tarfile
import unicodedata
import wave
from pathlib import Path

import numpy as np
from opencc import OpenCC
from rapidfuzz.distance import Levenshtein

from replay import asset, build, capture, decode

FLEURS = ("https://huggingface.co/datasets/google/fleurs/resolve/"
          "70bb2e84b976b7e960aa89f1c648e09c59f894dd/data/cmn_hans_cn/")
MODEL = ("https://huggingface.co/ggerganov/whisper.cpp/resolve/"
         "5359861c739e955e79d9a303bcbc70fb988958b1/ggml-small.bin")

# Zero-based TSV rows. Include immediate repetitions, numbers, place names,
# Latin words and boundaries on either side of 30 and 60 seconds.
CASES = [
    [7, 9, 94, 201, 266, 266, 380, 12, 40, 0, 335, 100, 109],
    [380, 94, 7, 9, 201, 266, 266, 380],
    [266, 380, 266, 40, 7, 94, 201, 94, 9, 7, 40, 380, 100],
    [380, 94, 7, 9, 201, 266, 266, 380, 94, 7, 9, 201, 266, 266],
]
SIMPLIFY = OpenCC("t2s")


def normalize(text):
    value = SIMPLIFY.convert(unicodedata.normalize("NFKC", text)).casefold()
    return "".join(c for c in value if c.isalnum())


def trim(samples):
    frames = samples[:len(samples) // 320 * 320].astype(float).reshape(-1, 320)
    rms = np.sqrt(np.mean(np.square(frames), axis=1))
    active = np.flatnonzero(rms >= np.quantile(rms, .99) * .15)
    return samples[max(0, active[0] - 5) * 320:(active[-1] + 6) * 320].tobytes()


def corpus(cache, download):
    labels = asset(cache / "dev.tsv", FLEURS + "dev.tsv",
                   "6b4efd804b543048feb278db06f3b58b5ea171cdd4ba072e328ad630ca25384b", download)
    audio = asset(cache / "dev.tar.gz", FLEURS + "audio/dev.tar.gz",
                  "3bc33212d5974eef7feb04bc4792458d6cd7e14ff10a1a24772f3c45ea87a822", download)
    rows = [line.split("\t") for line in labels.read_text(encoding="utf-8").splitlines()]
    names = {rows[i][1]: i for case in CASES for i in case}
    items = {}
    with tarfile.open(audio, mode="r|gz") as archive:
        for member in archive:
            index = names.get(Path(member.name).name)
            if index is None or not member.isfile():
                continue
            if not 44 < member.size < 20_000_000 or index in items:
                raise ValueError("Unexpected audio member")
            pcm = trim(decode(archive.extractfile(member).read()))
            reference = normalize(re.sub(r"\([^()]+\)", "", rows[index][2]))
            items[index] = pcm, reference
    return items


def recognize(cli, model, audio):
    result = subprocess.run(
        [cli, "-m", model, "-t", "4", "-l", "zh", "-nt", "-np", "-f", "-"],
        input=audio, capture_output=True, check=True, timeout=180,
    )
    text = normalize(result.stdout.decode())
    if not text:
        raise ValueError("Empty local recognition")
    return text


def score(reference, text, boundaries):
    errors = Levenshtein.editops(reference, text)
    return {"edits": len(errors),
            "near_join_edits": sum(any(b - 6 <= op.src_pos < b + 6 for b in boundaries)
                                   for op in errors),
            "anchor_count_errors": {key: text.count(key) - reference.count(key)
                                    for key in ("1767", "7月", "wifi", "阿根廷", "摩尔多瓦")}}


def check(case, items, program, cli, model):
    audio = bytearray()
    reference = ""
    gaps = []
    for index in case:
        clip, label = items[index]
        audio.extend(clip)
        reference += label
        gaps.append((len(audio), len(reference)))
        audio.extend(bytes(240 * 32))
    reason, onset, stop, saved, data = capture(program, bytes(audio), emit_waves=True)
    if reason != "end" or not onset or saved != stop or stop * 32 < len(audio):
        raise ValueError("Missing onset, clipped speech or premature endpoint")
    parts, joined, boundaries = [], bytearray(), []
    while data:
        if len(data) < 8 or data[:4] != b"RIFF":
            raise ValueError("Truncated or invalid RIFF header")
        size = struct.unpack_from("<I", data, 4)[0] + 8
        if not 44 <= size <= len(data):
            raise ValueError("Invalid RIFF chunk size")
        part, data = data[:size], data[size:]
        with wave.open(io.BytesIO(part)) as source:
            if source.getparams()[:3] != (1, 2, 16000) or not 0 < source.getnframes() <= 480000:
                raise ValueError("Invalid part format or length")
            joined.extend(source.readframes(source.getnframes()))
        parts.append(part)
        if data:
            gap = next((b for start, b in gaps if start <= len(joined) <= start + 240 * 32), None)
            if gap is None:
                raise ValueError("Missed an available inter-phrase join")
            boundaries.append(gap)
    if joined != audio + bytes(stop * 32 - len(audio)) or len(parts) != (stop + 29999) // 30000:
        raise ValueError("Unexpected part count or changed samples")
    report = {"source_ms": len(audio) // 32, "decision_ms": stop,
              "part_ms": [(len(p) - 44) // 32 for p in parts], "characters": len(reference)}
    if cli:
        whole = io.BytesIO()
        with wave.open(whole, "wb") as output:
            output.setparams((1, 2, 16000, 0, "NONE", "not compressed"))
            output.writeframes(joined)
        original = recognize(cli, model, whole.getvalue())
        split = "".join(recognize(cli, model, part) for part in parts)
        report["unsplit"] = score(reference, original, boundaries)
        report["split"] = score(reference, split, boundaries)
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cache", type=Path)
    parser.add_argument("--download", action="store_true")
    parser.add_argument("--whisper-cli", type=Path, help="Also measure actual ASR with whisper.cpp v1.9.6")
    args = parser.parse_args()
    program = build()
    items = corpus(args.cache, args.download)
    model = None
    if args.whisper_cli:
        model = asset(args.cache / "ggml-small.bin", MODEL,
                      "1be3a9b2063867b937e64e2ec7483364a79917e157fa98c5d94b5c1fffea987b", args.download)
    for case in CASES:
        print(json.dumps(check(case, items, program, args.whisper_cli, model)), flush=True)


if __name__ == "__main__":
    main()
