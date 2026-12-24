# /// script
# requires-python = ">=3.12"
# dependencies = ["pyarrow==27.0.0", "numpy==2.5.5", "soundfile==0.14.0"]
# ///
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Score the shipped Roamie capture path on LiveKit EoT Bench v1.1 (CC BY 4.0)."""

import argparse
import json
import math
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import pyarrow.parquet as parquet

from interruptions import probe
from replay import FRAME_BYTES, asset, build, capture, decode

SOURCE = ("https://huggingface.co/datasets/livekit/eot-bench-data/resolve/"
          "ae834af9e9bddf73d1f550c190aaeb99bf31f523/data/")
FILES = {
    "zh": [("zh/validation-00000-of-00001.parquet",
            "eeb9193e3ac5516ff250f7353a06babef6feefa31a81a1920f85289c4aea073e")],
    "en": [("en/validation-00000-of-00002.parquet",
            "52bf7ff71e83d0214d744693839f8a6b14e78e0f26db20dfdb7f589453a50103"),
           ("en/validation-00001-of-00002.parquet",
            "9737b395ee1ee3479cbbc9ee58490e9526b82412d8e1827b5084c4d876f04a8b")],
}
EXPECTED = {"zh": {"general": 344},
            "en": {"general": 400, "accented": 800, "short_turns": 544, "hold_only": 544}}


def replay(program, row, with_playback):
    pcm = decode(row["audio"]["bytes"])
    spans = row["silence_spans"]
    hold = spans[-1]["label"] == "hold"
    reason, onset, stop, saved, _ = capture(
        program, pcm.tobytes(), trailing_silence=not hold,
    )
    decision = reason == "end"
    delay = None
    if hold:
        outcome = {"end": "early", "timeout": "held", "limit": "limit"}[reason]
    else:
        end, = (s["start"] for s in spans if s["label"] == "eot")
        delay = round(stop - end * 1000, 2) if decision else None
        outcome = reason if not decision else ("early" if delay < 0 else "complete")
    # Score the first decision only. Unreached pauses are not successful holds.
    pauses = [s for s in spans if s["label"] == "hold" and s["start"] * 1000 <= stop]
    inside = decision and any(stop < s["end"] * 1000 for s in pauses)
    words = row["words"]
    result = {"cohort": "hold_only" if hold else row["cohort"], "outcome": outcome,
            "onset_ms": onset, "decision_ms": stop, "retained_ms": saved, "delay_ms": delay,
            "holds_reached": len(pauses), "in_hold": inside,
            "word_span_ms": round((words[-1]["end"] - words[0]["start"]) * 1000) if words else None,
            "start_offset_ms": round(stop - saved - words[0]["start"] * 1000)
            if decision and words else None}
    if with_playback:
        audio = pcm.tobytes()
        aligned = audio + bytes((-len(audio)) % FRAME_BYTES + 50 * FRAME_BYTES)
        paused, interrupted = probe(program, aligned)
        result.update(paused_ms=paused, interrupted_ms=interrupted)
    return result


def summarize(rows):
    delays = sorted(r["delay_ms"] for r in rows if r["outcome"] == "complete")
    counts = {name: sum(r["outcome"] == name for r in rows)
              for name in ("early", "complete", "timeout", "limit", "held")}
    if sum(counts.values()) != len(rows):
        raise ValueError("Unexpected turn outcome")
    summary = {**counts, "total": len(rows),
            "without_onset": sum(not r["onset_ms"] for r in rows),
            "holds_reached": sum(r["holds_reached"] for r in rows),
            "ended_in_hold": sum(r["in_hold"] for r in rows),
            "start_late_120ms": sum((r["start_offset_ms"] or 0) > 120 for r in rows),
            "p50_ms": delays[math.ceil(0.50 * len(delays)) - 1] if delays else None,
            "p95_ms": delays[math.ceil(0.95 * len(delays)) - 1] if delays else None}
    if "paused_ms" in rows[0]:
        summary.update(paused=sum(r["paused_ms"] > 0 for r in rows),
                       interrupted=sum(r["interrupted_ms"] > 0 for r in rows))
    return summary


def mandarin_spans(rows):
    # File duration includes leading and trailing silence. Classify only after
    # replay so a file over 30 s cannot stand in for a long spoken turn.
    if any(row["word_span_ms"] is None for row in rows):
        raise ValueError("Missing Mandarin word times")
    groups = {"up_to_1s": [r for r in rows if r["word_span_ms"] <= 1000],
              "over_30s": [r for r in rows if r["word_span_ms"] > 30000],
              "over_60s": [r for r in rows if r["word_span_ms"] > 60000]}
    if {name: len(group) for name, group in groups.items()} != {
        "up_to_1s": 23, "over_30s": 16, "over_60s": 1,
    }:
        raise ValueError("Unexpected Mandarin duration cohorts")
    return {name: {"total": len(group), "complete": sum(r["outcome"] == "complete" for r in group)}
            for name, group in groups.items()}


def compare(old, rows):
    def success(row):
        return row["outcome"] in ("complete", "held")

    paired = list(zip(old, rows, strict=True))
    if any(a["cohort"] != b["cohort"] for a, b in paired):
        raise ValueError("Cannot compare different cohorts")
    both = [b["delay_ms"] - a["delay_ms"] for a, b in paired
            if a["outcome"] == b["outcome"] == "complete"]
    return {"paired_completions": len(both),
            "mean_added_ms": round(sum(both) / len(both), 2) if both else None,
            "rescued": sum(not success(a) and success(b) for a, b in paired),
            "lost": sum(success(a) and not success(b) for a, b in paired)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cache", type=Path)
    parser.add_argument("--download", action="store_true", help="Fetch only pinned public audio")
    parser.add_argument("--language", choices=FILES, default="zh")
    parser.add_argument("--with-playback", action="store_true",
                        help="Also test each onset with playback active and system echo control off")
    parser.add_argument("--program", type=Path, help="Replay binary saved from another build")
    parser.add_argument("--output", type=Path, help="Save numeric results without audio or text")
    parser.add_argument("--compare", type=Path, help="Pair with an earlier report on identical data")
    parser.add_argument("--check", action="store_true", help="Apply the Mandarin regression budget")
    args = parser.parse_args()
    if args.check and args.language != "zh":
        parser.error("Only Mandarin has a regression budget")
    program = args.program.resolve() if args.program else Path(build())
    files = FILES[args.language]
    rows = []
    with ThreadPoolExecutor(max_workers=6) as pool:
        for name, sha in files:
            path = asset(args.cache / name, SOURCE + name, sha, args.download)
            with parquet.ParquetFile(path) as table:
                for batch in table.iter_batches(batch_size=48, columns=[
                    "audio", "words", "silence_spans", "cohort",
                ]):
                    rows.extend(pool.map(lambda row: replay(program, row, args.with_playback), batch.to_pylist()))
    summary = {group: summarize([r for r in rows if r["cohort"] == group])
               for group in sorted({r["cohort"] for r in rows})}
    if {k: v["total"] for k, v in summary.items()} != EXPECTED[args.language]:
        raise ValueError("Unexpected cohorts or incomplete evaluation")
    if args.language == "zh":
        summary["general"]["by_word_span"] = mandarin_spans(rows)
    print(json.dumps(summary))
    report = {"sha256": [sha for _, sha in files], "summary": summary, "turns": rows}
    if args.compare:
        previous = json.loads(args.compare.read_text())
        if previous["sha256"] != report["sha256"]:
            raise ValueError("Cannot compare different datasets")
        report["paired"] = compare(previous["turns"], rows)
        print(json.dumps(report["paired"]))
    if args.output:
        with args.output.open("x") as out:
            json.dump(report, out)
    if args.check:
        zh = summary["general"]
        spans = zh["by_word_span"]
        if (spans["up_to_1s"]["complete"] < 23 or spans["over_30s"]["complete"] < 14
                or spans["over_60s"]["complete"] != 1):
            raise SystemExit("Short or extended Mandarin turn regression")
        if (zh["early"] > 17 or zh["timeout"] or zh["limit"] or zh["without_onset"]
                or zh["p50_ms"] > 1250 or zh["p95_ms"] > 1700
                or (args.with_playback and zh["interrupted"] < 0.99 * zh["total"])
                or report.get("paired", {}).get("lost")):
            raise SystemExit("Mandarin completion or latency regression")


if __name__ == "__main__":
    main()
