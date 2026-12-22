# Capture fixture

[`nihao.wav`](nihao.wav) is the synthetic Mandarin utterance “你好。” from [eSpeak NG](https://github.com/espeak-ng/espeak-ng) 1.52.0, voice `cmn` with the default parameters (`espeakng-loader` 0.2.4). Resample the complete waveform with SciPy `resample_poly` to 16,000 Hz, round and clamp to signed 16-bit samples, then store mono little-endian PCM in a canonical WAV. It contains no microphone recording. The [capture tests](../unit/capture.rs) derive low-level speech, interruption fragments and long utterances from this input.
