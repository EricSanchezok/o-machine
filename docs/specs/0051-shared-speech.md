# Shared speech service and interruptible turns

Artifact-Version: 1
Status: Approved

## Intent

Let authorized clients use one speech provider configuration and one voice on a machine. Preserve a single conversational history and allow a person to interrupt the phone's playback naturally.

## Contract

- The optional Speech extension exposes versioned recognition, synthesis and status actions over authenticated Control. It owns the provider, model selection, validated voice options, credentials and provider-specific traffic. It receives bounded utterances or selected text. It neither reads the full timeline nor submits user messages.
- Keep credentials in the OMS extension vault. Do not put bearer data, raw audio, provider response bodies or download URLs into diagnostics. Enforce request, response, time and concurrency limits. Refuse empty, invalid or oversized input before spending provider resources. Reject unsafe downloads and report an actionable failure without disclosing upstream details.
- Target one discovered instance. A machine-wide voice selection updates its managed configuration. Preview does not change the selected voice. A synthesis uses one loaded configuration version from start to finish. Distinguish a saved value from the revision currently in use. A missing or incompatible service leaves text chat usable.
- Clients provide local capture, output, route management, echo control, speech onset and endpoint detection. Start a hands-free session only from explicit foreground action. Preserve the beginning of speech when it interrupts playback. Interrupting audio never cancels server work. A recording sent as an attachment and a transcript submitted as text are different choices.
- Only confirmed, attributable replies can trigger hands-free synthesis. Never listen during manual read-aloud. Retire old session and operation IDs when interrupted, cancelled or muted. Do not reopen the microphone after backgrounding, a permission change or loss of focus without an eligible foreground transition. No parallel full-duplex conversation.

## Plan

Implement the isolated extension and provider adapter, then expose its typed actions to the mobile runtime. Connect the native audio session and renderer to the existing [domain model](0042-roamie-domain-contracts.md).

## Verification

Exercise real extension discovery, invalid inputs, credential redaction, interrupted and late completions, overlapping replies, unavailable services and configuration changes. Use authorized provider tests with non-personal English and Chinese samples. Separate emulator routing and synthetic audio checks from physical speaker echo and latency measurements.

## Evidence

- [Speech](../../extensions/speech/README.md) passed manifest, access, bounds and WAV normalization checks. The opt-in provider test synthesized and recognized the expected weekday in Mandarin and English using different voices.
- Two separately paired Control clients of an isolated OMS observed the same updated voice. Preview left the configuration intact and a service restart preserved the saved selection. An in-flight two-part reading kept its original voice during an edit. Another actor and a repeated final part were rejected.
- See [the mobile host](0050-roamie-mobile-host.md) for device verification. These service checks do not establish echo cancellation or physical output latency.
- The [shared capture buffer](../decisions/0067-roamie-capture.md) preserved lead samples and rejected cancelled, repeated, silent, short and over-limit recordings in tests. Both API 36 Android images exercised it through the generated bindings. Instrumentation reports sample-clock attack and tail, per-frame processing, stop-call time and elapsed time to the first output meter separately. These are synthetic measurements with no speaker-to-microphone path.
