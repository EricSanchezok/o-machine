# Speech

An optional, supervised `speech@1.0` extension for short turns. It has no kernel syscalls, model tools, conversation reader or message sender. Every authorized client of one instance shares its provider, voice and credential. A second installation has its own namespace, vault and settings.

## Operator setup

Build `oms-ext-speech` and package [the manifest](extension.toml) with the [extension bundle tool](../../scripts/build-extension-bundle.mjs). Install that bundle through `om ext install`. Pass the credential to `om ext config speech set --secret-stdin api_key` from a secret manager. Substitute the mounted instance ID if you chose a different one. Use `om control call speech.status` to inspect readiness. Readiness means a key is configured. Use a preview to check actual provider access.

The adapter uses Alibaba Cloud Model Studio in Beijing. It sends selected audio or the requested text to [Qwen ASR](https://help.aliyun.com/zh/model-studio/qwen-asr-api-reference) or [Qwen TTS](https://help.aliyun.com/zh/model-studio/qwen-tts-api) and supports a subset of the [voice catalogue](https://help.aliyun.com/zh/model-studio/qwen-tts-voice-list). Confirm provider terms and retention for your account before processing personal data. The daemon never writes speech content to disk. Signed result URLs are fetched over TLS from the exact result host without a bearer header or redirects.

## Client contract

Enable the `client` feature with default features disabled for a client build. Discover compatible instances by interface and action set, then construct `SpeechClient` using the selected namespace. Operations require an authorized Control actor or a permitted extension. Secret fields never enter status or speech responses.

| Action | Input | Output |
| --- | --- | --- |
| `status` | Empty object | Loaded revision, selected voice, options, provider, model identifiers and configuration readiness |
| `recognize` | `wave_base64`, canonical mono PCM16 WAVE at 16 kHz, 100 ms to 30 s | Final non-empty `text` |
| `synthesize` | `text` up to 120 characters, active `revision`, optional `reading` | `wave_base64`, 24 kHz mono PCM16 WAVE up to 25 s, voice and revision |
| `preview` | An advertised `voice` and `language` of `en` or `zh-Hans` | Same audio format, fixed sample with no setting change |

Use a fresh 32-hex-digit ID per multi-part reading. Supply `reading = {id, index, count}` in order, starting at zero, with the initial revision. The daemon remembers only the actor, reading ID, expected index, part count, revision, voice and a timestamp. It permits at most 32 parts per reading, eight open readings per actor and 64 in total. A new reading at capacity can replace only that actor's oldest idle reading. Idle readings expire after 90 seconds. A restart clears all readings. Wait for each reply before requesting the next part. A replay, out-of-order part, failed synthesis or cancelled provider call aborts the sequence. Each request uses the current vault credential. If the active voice changes, a valid continuation finishes in the original voice. Start a new reading after a failed request. The service admits three provider calls at a time and bounds each to 28 seconds.

For a machine-wide change, read the supervised owner's current redacted `ext.config.get`, patch only `voice`, and read back both saved and active revisions. A stored setting can precede its effective version. The current host does not provide conditional writes. Detect stale forms and observable conflicts, then let the user reload instead of retrying automatically.

## Tests

Run `cargo test -p om-ext-speech --all-features`. The ignored `mandarin_and_english_round_trip` test uses two synthetic phrases, incurs usage and needs a process-scoped DashScope test credential. No provider access is needed for the default suite. See [the contract](../../docs/specs/0051-shared-speech.md) for mobile acceptance.
