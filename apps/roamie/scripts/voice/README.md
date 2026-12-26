# Evaluate a hands-free call locally

Run from `apps/roamie`. The [replay adapter](../../core/tests/benchmark/replay.rs) feeds the production Rust recorder one 20 ms frame at a time. It has no provider, pairing or message connection. The [gateway tests](../../core/tests/integration/runtime/speech/dictation.rs) inspect actual Control requests and outbox delivery against a scripted service. Both are needed to distinguish early audio closure from early message submission.

## Fast regressions

```sh
cargo test --locked -p o-machine-roamie-core --test unit -- capture::
cargo test --locked -p o-machine-roamie-core --test unit -- voice_interaction::
cargo test --locked -p o-machine-roamie-core --test integration -- speech::dictation
npm --prefix mobile test
```

A correction during recognition belongs to one message. An addition after enqueue gets a fresh ID. Only an answer attributed to the latest request can play. Check both orders of the first result and the second endpoint, including a refused first request. A late result after mute or hangup cannot start another upload.

## Audio evaluation

Use Python 3.12 with [uv](https://docs.astral.sh/uv/). `--download` allows a missing pinned asset to be fetched. The dataset commands verify SHA-256 before replay. Keep the cache and numeric reports outside the checkout. No private speech, provider credentials or production services are needed.

```sh
cache=$(mktemp -d)
uv run --python 3.12 scripts/voice/turns.py "$cache" --download --check --with-playback --output "$cache/reference.json"
uv run --python 3.12 scripts/voice/turns.py "$cache" --language en --download
uv run --python 3.12 scripts/voice/joins.py "$cache" --download
uv run --python 3.12 scripts/voice/interruptions.py "$cache" --download --check
uv run --python 3.12 scripts/voice/onsets.py "$cache" --download --with-echo --check
```

The interruption check and `--with-echo` need FFmpeg on `PATH`. Allow about 6 GB for all audio and the optional local recognition model. To compare builds, run the first command on the reference and run the following on the candidate with the same cache. Never use the same file for reference and output. To prohibit network access after provisioning, omit `--download`, run uv with `--offline` and set `CARGO_NET_OFFLINE=true`. Retain numeric reports as needed and dispose of the dedicated cache after review.

```sh
uv run --python 3.12 scripts/voice/turns.py "$cache" --check --with-playback \
  --compare "$cache/reference.json" --output "$cache/candidate.json"
```

### First endpoint per turn

[LiveKit EoT Bench v1.1](https://huggingface.co/datasets/livekit/eot-bench-data/blob/main/README.md) supplies human-to-agent turns and labelled pauses. [The scorer](turns.py) pins the source revision, converts mono 16 kHz audio to PCM16 and adds three seconds of silence to complete clips. The detector cannot see annotations, future frames or file length. An English clip containing only a hold gets no added silence. All reports follow dataset order and contain no recording or transcript. Audio is used locally under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/).

- Count the first automatic endpoint before the annotated end as early. A recording limit and a missing endpoint are independent failures. Delay is measured from the annotated endpoint for completed turns only. Report nearest-rank median and 95th percentile together with completion counts.
- `holds_reached` counts labelled mid-turn pauses begun by the first decision. `ended_in_hold` counts closures inside those pauses. A closure during speech can also be early. The unit is a turn, unlike the [upstream pause-level evaluation](https://github.com/livekit/eot-bench). Results are not interchangeable.
- `start_late_120ms` compares the retained start with the first word timestamp. Alignment at the start of a file can include leading silence. Audit the signal before interpreting a difference as a lost syllable. Check `without_onset` even on hold-only clips where no endpoint is expected.
- The initial Mandarin budget allows at most 17 premature endpoints out of 344, zero missing onsets, timeouts or limit stops, median delay at most 1.25 seconds and a 95th percentile at most 1.70 seconds. Paired checks also reject any previously completed turn becoming incomplete. These are local regression limits on development data, not a guarantee for unseen speech. English general, accented and short-response groups are separate diagnostics. Some short clips share audio with another cohort.

The overall budget could hide a regression on every long turn. `by_word_span` measures the interval from the first annotated word to the end of the last, including internal pauses. Require all 23 turns lasting at most one second, at least 14 of the 16 turns above 30 seconds and the one turn above 60 seconds to complete. The last group is a subset of the second. These additional floors preserve the measured development result. A long hesitation can still cause an early endpoint.

With `--with-playback`, a second pass keeps the original microphone signal and starts in the no-echo-control playback state. Require at least 99% of Mandarin clips to confirm an interruption. This measures whether the near-end voice can take the turn. No far-end sound is mixed in. To measure false interruptions also run the paired speaker and noise tests below.

### Post-endpoint recognition

[The join probe](joins.py) uses fixed rows from the Mandarin development split of [Google FLEURS](https://huggingface.co/datasets/google/fleurs) under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/). It trims margins by 20 ms RMS windows, retains 100 ms of context on either side and spaces phrases by 240 ms. The composites exercise place names, numbers, repetitions and changes near the provider limit. They are read speech with constructed pauses, unsuitable for inferring conversational intent.

The probe rejects missing samples, extra parts, oversized requests, early closure and cuts outside available gaps in these fixtures. For a separate transcription diagnostic, build [whisper.cpp v1.9.6](https://github.com/ggml-org/whisper.cpp/tree/v1.9.6) and supply the path to `whisper-cli`. Only this mode uses [the multilingual small model](https://huggingface.co/ggerganov/whisper.cpp/blob/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-small.bin).

```sh
uv run --python 3.12 scripts/voice/joins.py "$cache" --download --whisper-cli "$whisper_cli"
```

The same retained samples go to the local recognizer whole and as actual WAV requests. Compare normalized edit counts against the source text, edits within six characters on each side of each join, and signed anchor count differences. The scorer removes parenthetical glosses, normalizes Unicode and case, converts to simplified Chinese and keeps letters and numbers. Inspect changes in names, repetition and boundary errors independently of PCM checks. Local model errors and external service accuracy are separate outcomes.

### Speaker leakage and barge-in

[The microphone manifest](aec.tsv) pins ICASSP 2022 test recordings 13–36 by filename in each group from the [Microsoft AEC Challenge](https://github.com/microsoft/AEC-Challenge/tree/8f861f0f8ffca26a3d1d16f17f2594ea89abe7ac/datasets/test_set_icassp2022). Review the [source terms](https://github.com/microsoft/AEC-Challenge#dataset-licenses) before use. The [probe](interruptions.py) converts the recordings to mono 16 kHz PCM16. Keep the recordings local.

On far-end-only microphones, allow a tentative pause, preserve 0–200 ms of residual audio in 40 ms steps, then replace the rest with silence. No such tail may confirm a takeover. All near-end-only signals must still interrupt. Also report raw far-end and double-talk onsets without muting anything. Unmodified far-end speech can fool a local voice detector. A double-talk onset alone cannot identify the speaker.

### Short utterances and room noise

[The onset scorer](onsets.py) streams the [Speech Commands v0.02 archive](https://www.tensorflow.org/datasets/catalog/speech_commands) by Pete Warden ([paper](https://arxiv.org/abs/1804.03209), [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/)). The download is about 2.4 GB. Use the official test split for yes, no and stop. Replay each word alone, then during playback with system echo control disabled. A tentative pause gives the user a chance to speak. A confirmed interruption takes the turn. A single short syllable can end before the loudspeaker has decayed. Report both counts.

- For each word require at least 95% normal onsets and at least 97% tentative pauses. Without system echo control, require at least 70% confirmed interruptions overall and 45% for each word. The per-word minimum catches lost short corrections such as “stop” that the other words can mask. Report detection for each word separately. This test does not run transcription.
- Replay non-overlapping five-second windows of the bicycle, dishes, tap, pink noise and white noise at their original levels. Reject any onset or playback pause. Exclude the person imitating a cat.
- With `--with-echo`, retain 200 ms of each far-end microphone signal after a pause, then substitute one second from each background at three levels. Choose 24 different one-second offsets per source, evenly spread over its five-second windows. Scale each enclosing window to −50, −40 and −30 dBFS RMS. At most 18 out of the 360 transitions may take the turn. Report counts per source and level so failure clusters remain visible. This is a constructed stress test. It does not model the full room impulse response or the behavior of the device echo canceller.

## Installed application and hardware

Follow [Android and Swift checks](../../mobile/README.md#android-reference). Keep the emulator microphone isolated from host input. In a disposable chat verify that repeated starts never revert to idle before hangup, the first input frame enables the meter, and a fixed route retains one recorder and audio focus across recognition and replies. Hold the first recognition or reply on the test service until the next utterance reaches the recorder. Verify which message reaches synthesis. Repeat while output is active, after mute and on leaving the app.

Test the target physical devices separately before release. Verify actual speaker and earpiece levels, wired and Bluetooth removal, echo and double-talk with playback audible. Report service response time, output-meter onset and audible sound separately. A host probe or a synthetic microphone cannot establish acoustic performance.
