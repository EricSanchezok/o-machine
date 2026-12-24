# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Shared local inputs and the production capture adapter. No provider connections."""

import hashlib
import io
import shutil
import subprocess
import tempfile
import json
from pathlib import Path
from urllib.request import urlopen

import numpy as np
import soundfile

ROOT = Path(__file__).resolve().parents[2]
FRAME_BYTES = 640  # 20 ms, signed mono 16 kHz


def verify(path, expected):
    with path.open("rb") as source:
        if hashlib.file_digest(source, "sha256").hexdigest() != expected:
            raise ValueError(f"Wrong SHA-256 for {path.name}")


def asset(path, url, digest, download):
    if not path.exists() and download:
        path.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=path.parent) as tmp:
            part = Path(tmp) / "download"
            with urlopen(url, timeout=120) as source, part.open("xb") as target:
                shutil.copyfileobj(source, target)
            verify(part, digest)
            path.hardlink_to(part)
    verify(path, digest)
    return path


def decode(data):
    # Some cohorts use float WAV. Reading those directly as int16 with
    # libsndfile rounds speech in [-1, 1] to nearly all zeros.
    samples, rate = soundfile.read(io.BytesIO(data), dtype="float64")
    if rate != 16000 or samples.ndim != 1 or not np.isfinite(samples).all():
        raise ValueError("Expected finite mono 16 kHz audio")
    return np.clip(np.rint(samples * 32768), -32768, 32767).astype("<i2")


def build():
    result = subprocess.run(
        ["cargo", "build", "--locked", "--example", "replay-capture",
         "--config", "profile.dev.package.earshot.opt-level=3", "--message-format=json-render-diagnostics"],
        cwd=ROOT, stdout=subprocess.PIPE, check=True,
    )
    return next(item["executable"] for item in map(json.loads, result.stdout.splitlines())
                if item.get("target", {}).get("name") == "replay-capture" and item.get("executable"))


def capture(program, pcm, *, emit_waves=False, trailing_silence=True):
    # Do not add silence to a clip ending in an intentional mid-turn hold.
    # Neither lengths, annotations nor a forced endpoint enter the detector.
    aligned = len(pcm) - len(pcm) % FRAME_BYTES
    audio = (pcm + bytes((-len(pcm)) % FRAME_BYTES + 150 * FRAME_BYTES)
             if trailing_silence else pcm[:aligned])
    command = [program, "--emit-waves"] if emit_waves else [program]
    result = subprocess.run(command, input=audio, capture_output=True, check=True, timeout=90)
    header, data = result.stdout.split(b"\n", 1)
    reason, onset, stop, saved = header.decode("ascii").split()
    if reason not in ("end", "timeout", "limit") or (not emit_waves and data):
        raise ValueError("Unexpected replay result")
    return reason, int(onset), int(stop), int(saved), data
