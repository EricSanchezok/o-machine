# Speech

One supervised `omachine/speech` instance gives authorized clients independent dictation and read-aloud services and one shared voice. It owns provider requests and the lifetime of a reading. It has no kernel syscalls, model tools, conversation access or message sender. Additional instances have their own namespaces, vaults and settings.

## Operator setup

Install a [bundle](../../scripts/build-extension-bundle.mjs) containing [the manifest](extension.toml) and `oms-ext-speech`. In Homie, open the instance settings. Enter a Beijing Model Studio API key, choose a voice if desired and save. The default voice is the first entry in the [model catalogue](src/providers/qwen-voices.tsv). In Roamie, use [Speech settings](../../apps/roamie/mobile/README.md#daily-paths) to audition voices and explicitly confirm changes for all clients of this instance.

For CLI provisioning, substitute the mounted instance ID for `speech`. Pipe the key from a secret manager into `om ext config speech set --secret-stdin api_key`. Inspect the loaded configuration with `om control call speech.status`. A configured direction passed local checks. A preview tests actual synthesis access.

### Advanced settings

Set `recognition_provider` and `synthesis_provider` independently. All settings reload live. Use `om ext config speech unset` with the relevant keys to restore defaults or remove unused credentials.

| Provider | Settings for that direction |
| --- | --- |
| `dashscope` (default) | The shared `api_key` is used only for Beijing DashScope. [ASR](https://help.aliyun.com/zh/model-studio/qwen-asr-api-reference) defaults to `qwen3-asr-flash` and [TTS](https://help.aliyun.com/zh/model-studio/qwen-tts-api) to `qwen3-tts-flash`. An optional model ID must speak the same protocol. |
| `openai-compatible` | Set the direction's `*_base_url` including the API prefix and its `*_model`. Recognition posts a multipart file and model to [audio/transcriptions](https://developers.openai.com/api/reference/resources/audio/subresources/transcriptions/methods/create/) and reads JSON text. Synthesis posts JSON to [audio/speech](https://developers.openai.com/api/reference/resources/audio/subresources/speech/methods/create/) and expects mono PCM16 WAVE at 24 kHz. |
| `disabled` | This direction is off. The other remains independently usable. |

For example, keep DashScope dictation and use a local reader on the OMS host.

```sh
om ext config speech set synthesis_provider=openai-compatible \
  synthesis_base_url=http://127.0.0.1:8000/v1 synthesis_model=local \
  'voices=["Samantha","Daniel"]' voice=Daniel
```

- `voice` accepts a model-specific ID. `voices` supplies up to 64 ordered choices. Duplicates collapse and the active voice remains selectable. When no list is supplied, the default synthesis model suggests [Qwen voices](https://help.aliyun.com/zh/model-studio/qwen-tts-voice-list). Other models require a voice or a list. Omit `voice` to use the first choice.
- `synthesis_speed` is available for compatible synthesis endpoints. The multiplier ranges from 0.25 to 4. At normal speed (1) the provider request omits the field. Check that the service supports speed changes.
- Use HTTPS for remote services. Anonymous HTTP is allowed only at numeric loopback addresses on the OMS host. Credentials, query strings and fragments are forbidden in base URLs. Requests never follow redirects. Signed DashScope audio downloads use verified DashScope China OSS result hosts without a bearer header.
- Compatible endpoints can be anonymous. When a bearer token is required, Homie binds it to the exact API base. For the CLI, pipe the HTTPS base URL, one space and the token together into `om ext config speech set --secret-stdin recognition_credential` or `synthesis_credential`. Changing the normalized host, port or API path requires replacing or clearing that credential. No fallback sends a key to another service.

Confirm the selected services' data policies before sending audio or text. Speech keeps request content in memory. Provider errors and downloaded URLs stay out of diagnostics. Clients never receive vault contents.

## Client contract

Build `om-ext-speech` with default features disabled and the `client` feature. Discover `speech@1.1` by interface and action set, then construct [SpeechClient](src/client.rs) using the selected namespace. Operations require an authorized Control actor or a permitted extension. See [the contract](src/contract.rs) for the typed wire fields and limits.

| Action | Input | Output |
| --- | --- | --- |
| `status` | Empty object | Loaded revision, provider labels, model IDs, separate recognition and synthesis states, voice IDs, localized labels and optional speed. `configured` requires both directions. |
| `recognize` | `wave_base64`, canonical mono PCM16 WAVE at 16 kHz, 100 ms to 30 s | Final non-empty `text` |
| `recognize_part` (optional) | Same recording and the `revision` returned by status before the first part | Same text response. A revision mismatch rejects the request before contacting a provider. The caller owns ordering and assembly. |
| `synthesize` | `text` up to 120 characters, initial `revision`, optional `reading` | `wave_base64`, 24 kHz mono PCM16 WAVE up to 25 s, voice and revision |
| `synthesize_next` (optional) | `reading`, zero-based `block`, `text` on block zero only, pinned `revision` after the first response | One canonical WAVE, voice, revision and `more` within this part |
| `preview` | Advertised `voice`, `language` of `en` or `zh-Hans`, optional `revision` and supported `synthesis_speed` | Same audio format, fixed sample with no setting change |

Use a fresh 32-hex-digit ID for each multi-part reading. Send `reading = {id, index, count}` in order from index zero with the original revision. Await each reply before sending the next part. The destination, model, voice and speed stay fixed for that reading. Each part uses the current credential. A stale sequence, failed synthesis, cancellation or continuation against a disabled or different destination requires starting over.

The service admits three provider calls at once with a 28-second deadline per operation. A reading has at most 32 parts. Up to eight readings per actor and 64 in total may remain open. At capacity, a new reading can replace only the same actor's oldest idle reading. Idle readings expire after 90 seconds. A restart clears them all.

### Progressive playback

Keep the four required 1.1 actions for discovery. Only choose `ReadingMode::Progressive` if the selected instance also lists `synthesize_next`. Otherwise choose `ReadingMode::WholeParts` with the loaded status revision. [SpeechReader](src/client/reading.rs) takes the namespace, a fresh reading ID, the ordered text parts and that mode. Pull `next_wave` serially with the same authenticated client. Stop when it returns no audio. Discard the reader after an interruption or failure.

The initial pull can omit the revision. Pass the returned revision on every later pull. While `more` is true, increment `block`, keep the same `reading` and omit text. When it is false, advance the part index and start the new part at block zero. Each part yields at most 32 nonempty blocks totaling at most 25 seconds. Only the original actor can advance. A waiting stream releases its response and provider slot after four idle seconds or the original 28-second deadline, whichever is earlier. Do not repeat a lost pull or fall back to a second provider call after submission.

For the stock DashScope voice model, the [event reader](src/providers/dashscope/events.rs) accepts [streamed audio](https://help.aliyun.com/zh/model-studio/qwen-tts-api) and requires a successful terminal event. Custom DashScope models keep the download path. Compatible providers may supply an ordinary or streamed mono PCM16 WAVE at 24 kHz. Only the canonical header permits early playback. Extra metadata goes through complete-file validation. [SynthesisStream](src/providers/playback.rs) rewrites block lengths from actual samples and enforces the total across blocks.

### Shared preferences

For shared preferences, verify the supervised owner's redacted `ext.config.get` against the loaded revision. Patch only changed, editable `voice` and `synthesis_speed` fields. Read back both saved and active revisions. A stored setting can precede its effective version. The host has no conditional write. Report observable conflicts and reload instead of retrying writes automatically.

## Verification

Run `cargo test -p om-ext-speech --all-features`. The [HTTP fixture](tests/integration/compatible.rs) exercises both operations without external services. The [progressive tests](tests/integration/progressive.rs) withhold the end of the waveform until the first block is playable, then verify every sample. The ignored `mandarin_and_english_round_trip` and `progressive_mandarin_and_english` tests use synthetic phrases, incur usage and need a process-scoped DashScope test credential. See [the acceptance contract](../../docs/specs/0056-speech-providers.md) for client coverage.
