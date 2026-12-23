# Roamie domain contracts and state transitions

Artifact-Version: 1
Status: Implemented

## Intent

Give the iOS and Android companion one deterministic model for durable conversation, concurrent Foreground activity and turn-based speech. Keep the production boundary in `apps/roamie/core`. Use the existing protocol and SDK directly. Keep Homie, the server, shared crates and extension contracts unchanged.

## Contract

### Ownership

- A paired channel belongs to one verified `MachineId` and one `SourceId`. Profiles and credentials have separate lifetimes. A stale callback cannot affect a subsequent session, including a switch away from and back to the same channel.
- The host supplies application state, network availability, device permissions and directories. Authentication, Data connectivity, Signal connectivity and synchronization have separate states. A revoked token stops automatic recovery. Optional capabilities can be absent.
- Commands describe requests. Receipts report only the operation that completed. Snapshots can restore a subscriber after a gap. Change notifications carry scope and revision without message bodies. Mobile contracts preserve large integer identifiers across a JavaScript boundary.
- Never include bearer tokens, pairing codes or signed URLs in general state. Keep message text, transcripts, filenames and private metadata out of diagnostics. Expose typed errors and actionable recovery independently of localized presentation.

### Messages and recovery

- A draft may be empty. A submitted message must have usable text or media. All input methods share one submission path. Preserve a stable local identity and idempotency key for retries of identical content. Keep attachments and same-channel reply targets unambiguous.
- Local queuing, uncertain delivery, server acknowledgment, persisted channel events, trajectory progress and external replies carry distinct evidence. A retry cannot silently alter the payload. Duplicate observations have no duplicate visible effect. Only an unsent or definitively refused message may be discarded. An uncertain send retains its retry identity.
- Only events owned by the paired channel contribute to its history. Reject foreign or malformed inputs without partial mutations. Acknowledgments and live events can advance observation independently of the last synchronized page. Advance durable progress only after committing the page with its history. An older history load cannot advance that progress.
- Recovery restores ordered pending sends and committed progress for the same channel. An interrupted send becomes uncertain. Native audio work and live trajectories expire with the session. The host can evict synchronized rows while keeping pending deliveries, uncommitted observations and active voice references.
- Track concurrent trajectories through binding, coalescing, rebasing, error and completion. A shared trajectory can own several inputs. Transient text, reasoning and tool frames never become chat messages or speech.
- Cleanup scopes distinguish cache eviction, session exit and removal of a pairing. A rebuildable cache cannot be the only copy of a pending send.

### Voice and presentation

- Support push-to-talk, manual playback of a visible reply and hands-free turn taking. Separate capture, recognition, waiting for a response and playback. Silence ends an utterance only after speech. Cancelled and interrupted operations ignore late native completions. Prevent automatic microphone feedback while speaking.
- Automatic playback requires a new, attributable assistant message for the active voice request. Optional `reply_to` can be absent. Ambiguous, unrelated, repeated or historical messages stay available for manual playback. Interrupted, offline or unsupported operations have explicit recovery paths.
- Keep avatar presentation derived from observable activity. Keep optional Bot, extension, push, model, settings and diagnostics projections independent of voice and delivery.

## Plan

Define typed values, snapshots, commands and errors. Isolate pure transitions from effectful adapters. Host audio, SQLite, networking, actual uploads, remote notification delivery, full duplex, FFI generation and UI remain separate implementation layers.

## Verification

Run the nested Roamie workspace format, strict Clippy and test suites plus the repository Rust checks and shared gates. Exercise observable transitions with real protocol values and deterministic session, concurrency, interruption, redaction and serialization cases. Keep the unit suite independent of devices, transport, clocks, databases and models. Verify the retry contract separately with a loopback gateway and the shared SDK.

## Evidence

- [Machine identity](../../apps/roamie/core/tests/unit/machine_identity.rs) and [mobile contracts](../../apps/roamie/core/tests/unit/contracts.rs) exercise session isolation, capability discovery, redaction and lossless identifier representation.
- [Delivery](../../apps/roamie/core/tests/unit/message_delivery.rs), [channel history](../../apps/roamie/core/tests/unit/channel_history.rs) and [process recovery](../../apps/roamie/core/tests/unit/recovery.rs) cover reordering, atomic validation, retry identity and history eviction.
- [Concurrent trajectories](../../apps/roamie/core/tests/unit/chat_reducer.rs) and [voice interaction](../../apps/roamie/core/tests/unit/voice_interaction.rs) cover late events, attribution and interruptions.
- [Gateway redelivery](../../apps/roamie/core/tests/integration/runtime/delivery.rs) verifies that reconnecting, replaying and retrying a send with a lost acknowledgment leaves one persisted channel event.
- [Bridge mappings](../../apps/roamie/ffi/tests/unit/ffi_mapping.rs) verify full-width numeric identifiers, canonical input and typed recovery without parser diagnostics.
