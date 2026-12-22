# Independently configured speech recognition and synthesis

Artifact-Version: 1
Status: Implemented

## Intent

Give one managed Speech instance a shared voice across authorized clients. An operator can select a different service for each direction, use a local service or leave a direction off. Keep common choices on the phone and provider credentials in OMS. Retain the [short-turn and interruption rules](0051-shared-speech.md).

## Contract

- Keep the four required Control operations. Clients may negotiate [progressive playback](0057-roamie-conversation-continuity.md#progressive-playback) as an additional action. Extend the status response in `speech@1.1` with independent recognition and synthesis configuration states, provider labels and supported synthesis controls. Preserve the 1.0 status fields and the managed `api_key` and `voice` keys. Configuration describes local readiness, never proof of remote access.
- One DashScope credential is sufficient for the default experience. The operator can choose models, custom voice identifiers, a bounded list of choices and compatible audio endpoints. An advertised voice is a choice, never a compiled allowlist for configuration. Preview accepts only current choices and does not change the saved voice.
- Validate each direction independently. A failure in one never prevents inspecting status or using the other. Do not send credentials to a different endpoint, follow redirects or expose credentials, request content, server URLs or upstream errors in status and diagnostics. Keep the existing authorization, canonical audio, concurrency, deadlines and bounded resources. Permit cleartext only for anonymous numeric loopback endpoints on OMS.
- Pin synthesis settings for a whole reading. Use the current credential on each part and retire a sequence when its destination is disabled or changes. Never send a continuation to a replacement endpoint.
- In Homie, offer a single key and shared voice for the default setup. Keep providers, model overrides, endpoint authorization, speed and custom choices under advanced settings. Keep unrelated extensions on their existing forms.
- On Roamie, dictation requires recognition, read-aloud requires synthesis and conversation requires both. Audio messages remain independent. Keep primary settings focused on choosing, previewing and explicitly confirming machine-wide changes. Expose advanced service information on demand. Use the existing bilingual design system. Preserve saved versus loaded revisions, application lifecycle, preview ownership and the explicit choice between multiple instances.
- Keep service-specific protocol code inside the extension. No kernel, gateway, protocol crate, provider keys on devices, new model tools, full-duplex media session or automatic failover.

## Plan

Resolve the loaded snapshot inside Speech, implement the two audio protocols and bind long readings to their initial settings. Project typed capabilities into the mobile runtime and both platforms. Expose bounded, revision-checked choices on the phone and operator setup in Homie. See [the decision](../decisions/0081-speech-providers.md) and [operator reference](../../extensions/speech/README.md).

## Verification

Check manifest defaults, mixed providers, custom voices, disabled and incomplete directions, incompatible destinations, key rotation, malformed audio, stale saves, cancelled operations and changed settings between parts. Exercise actual HTTP requests with a local fixture. Run the root and Roamie workspace checks and the mobile suite. Inspect English and Simplified Chinese screens on Android.

## Evidence

- [Speech tests](../../extensions/speech/tests/integration/compatible.rs) exercise multipart recognition, WAVE synthesis, preview, partial configurations, reading continuity and rejected upstream responses with local HTTP services. [Client checks](../../extensions/speech/tests/integration/client.rs) cover third-party responses. The default suite uses no remote provider.
- [Roamie integration](../../apps/roamie/core/tests/integration/runtime/speech/mod.rs) uses a real gateway and extension connection with controlled configuration reloads. It covers speed-only edits, implicit voices, stale forms, read-back and restricted fields. [Mobile tests](../../apps/roamie/mobile/tests/unit/speechPreferences.test.ts) cover localized search and draft isolation.
- A disposable OMS loaded the locally built bundle. An Android emulator paired with it, previewed local synthesis, saved a new voice and rate, and read back the settings after restart. A competing edit was preserved. Checks included English and Simplified Chinese, both appearances, enlarged text and density changes. The [preview-only runner](../../apps/roamie/mobile/tests/e2e/android_speech.py) also verified the configured voice over the native bridge. A local transcription fixture verified the exact upload and returned fixed text.
- [Homie tests](../../apps/homie/web/tests/speech.test.mjs) cover key handling, endpoint changes, provider defaults and independent validation. Chromium exercised the actual dialog with an isolated test bridge. The CLI carried shared preference changes in both directions between that dialog and the paired Android app.
- Kotlin and Swift binding tests, Android audio lifetime instrumentation, Swift host probes and Mac Catalyst type checks passed. These checks exclude a paid provider round trip, a complete live model conversation, a Tauri process and physical device tests.
