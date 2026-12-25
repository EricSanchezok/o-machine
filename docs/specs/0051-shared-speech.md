# Shared speech service and interruptible turns

Artifact-Version: 1
Status: Approved

The [provider contract](0056-speech-providers.md) extends the original service with independent recognition and synthesis settings. The capture, interruption and turn rules here still apply.

## Intent

Let authorized clients use one speech provider configuration and one voice on a machine. Preserve a single conversational history and allow a person to interrupt the phone's playback naturally.

## Contract

- Both holding and tapping the microphone use the same push-to-talk capture. A tap after permission starts capture in the composer. Granting permission alone never opens the microphone. The time limit stops recording and preserves the clip until send or cancel. An ordered, session-scoped voice snapshot lets the device reject late capture requests without copying chat history. Losing the network during online dictation retires the capture and dismisses the recording controls. Finishing or cancelling targets one recording. Leaving the foreground or dismissing the recorder cancels it. Releasing an old gesture cannot send a later recording.

- The optional Speech extension exposes versioned recognition, synthesis and status actions over authenticated Control. It owns the provider, model selection, validated voice options, credentials and provider-specific traffic. It receives bounded utterances or selected text. It neither reads the full timeline nor submits user messages.
- Keep credentials in the OMS extension vault. Do not put bearer data, raw audio, provider response bodies or download URLs into diagnostics. Enforce request, response, time and concurrency limits. Refuse empty, invalid or oversized input before spending provider resources. Reject unsafe downloads and report an actionable failure without disclosing upstream details.
- Target one discovered instance. A machine-wide voice selection updates its managed configuration. Preview does not change the selected voice. A synthesis uses one loaded configuration version from start to finish. Distinguish a saved value from the revision currently in use. A missing or incompatible service leaves text chat usable.
- Clients provide local capture, output, route management, echo control, speech onset and endpoint detection. Start a hands-free session only from explicit foreground action. Preserve the beginning of speech when it interrupts playback. Interrupting audio never cancels server work. A recording sent as an attachment and a transcript submitted as text are different choices.
- Only confirmed, attributable replies can trigger hands-free synthesis. Never listen during manual read-aloud. Retire old session and operation IDs when interrupted, cancelled or muted. Do not reopen the microphone after backgrounding, revocation or mute without a new eligible gesture. Follow the [visible-window contract](0057-roamie-conversation-continuity.md) for focus transfers and recoverable turn failures. No parallel full-duplex conversation.

## Plan

Implement the isolated extension and provider adapter, then expose its typed actions to the mobile runtime. Connect the native audio session and renderer to the existing [domain model](0053-roamie-domain-contracts.md).

## Verification

Exercise real extension discovery, invalid inputs, credential redaction, interrupted and late completions, overlapping replies, unavailable services and configuration changes. Use authorized provider tests with non-personal English and Chinese samples. Separate emulator routing and synthetic audio checks from physical speaker echo and latency measurements.

## Evidence

- [Reading sequence tests](../../extensions/speech/tests/unit/readings.rs) cover dropped synthesis, overlapping, malformed and replayed parts, late completions, and capacity isolation after 64 abandoned readings by one actor. The [opt-in provider test](../../extensions/speech/tests/integration/main.rs) also verifies a final part with a changed active voice and revision in both readings.

- [Speech](../../extensions/speech/README.md) passed manifest, access, bounds and WAV normalization checks. The opt-in provider test synthesized and recognized the expected weekday in Mandarin and English using different voices.
- Two separately paired Control clients of an isolated OMS observed the same updated voice. Preview left the configuration intact and a service restart preserved the saved selection. An in-flight two-part reading kept its original voice during an edit. Another actor and a repeated final part were rejected.
- Two installed Android clients selected different candidates at the same revision. Preview did not change the service. After one saved Ethan, the stale form displayed the new active voice and retained Serena as the local candidate. Reopening confirmation showed Ethan as the previous value. A separate Control client verified that the rejected attempt did not advance the revision and that restoring Cherry succeeded. The existing patch API does not provide atomic compare-and-set.
- See [the mobile host](0050-roamie-mobile-host.md) for device verification. These service checks do not establish echo cancellation or physical output latency.
- The [shared capture buffer](../decisions/0067-roamie-capture.md) preserved lead samples and the last allowed frame and rejected cancelled, repeated, silent, short and excess input in tests. Both API 36 Android images exercised it through the generated bindings. Instrumentation reports sample-clock attack and tail, per-frame processing, stop-call time and elapsed time to the first output meter separately. These are synthetic measurements with no speaker-to-microphone path.
- The [recording probe](../../apps/roamie/mobile/modules/roamie-core-bridge/android/tests/instrumentation/dev/omachine/roamie/bridge/RecordingGesturesTest.kt) exercised tap, slide, OS cancellation and silent input on the installed Android app. Permission denial offered Settings. Granting permission left the microphone closed. The installed composer counted down and kept a capped recording until explicit action. AppOps showed no active recorder after cancellation, backgrounding and three disconnects during dictation on the AOSP image. Returning online kept the recorder closed.
- The [Swift voice probe](../../apps/roamie/mobile/tests/apple/VoiceProbe.swift) used a virtual input and the live test service. It rejected an earlier recording’s finish and cancel commands, transcribed the current one, and stopped on network loss. This covers host coordination and conversion on macOS. Hardware capture and audio routing still need an iPhone.
