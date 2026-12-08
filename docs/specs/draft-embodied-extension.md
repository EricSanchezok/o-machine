# Universal Real-Time Embodied Dual-Brain Extension (`extensions/embodied`)

Artifact-Version: 1
Status: Draft

## Intent

Provide a domain-neutral, first-party hot-pluggable real-time embodiment runtime extension (`extensions/embodied`, package `om-ext-embodied`: `extension.toml` + `oms-ext-embodied` + `om-embodied`) over O-Machine's existing `om-ext/0-alpha` `ExtensionPlane` (`WS /v1/extension`) with **zero modifications to `crates/*`, `apps/server`, or `apps/cli`**.

Core design principles ("mechanism, not policy"):

- **Brain (System 2)**: Standard O-Machine specialist `Bot` running on core's existing `bot_model` (general frontier LLM). All human-to-AI dialogue stays strictly on O-Machine's singleton `Foreground` mind; `om-ext-embodied` never opens a parallel chat channel bypassing `Foreground`.
- **Cerebellum (System 1)**: Pluggable, **100% remote API-driven** multi-model registry managed inside `om-ext-embodied` (`CerebellumRegistry`), supporting per-Body and per-Directive dynamic routing and fallback at realistic network frequencies (`1–20 Hz`), with zero bundled local inference runtimes and optional `cerebellum = none` Brain-only operation.
- **External Bodies ("Extension of an Extension", System 0)**: Mirrors `extensions/mcp`: only `om-ext-embodied` installs into `oms` (`om ext install embodied`), while third-party **Body Adapters** (games, simulations, robot arms, humanoids — written in any language in external repositories) are registered and managed via `om embodied` over a minimal, domain-agnostic **Body Protocol (`om-body/0-alpha`)**, retaining local high-frequency control (`20–1000 Hz`) and physical safety watchdogs inside each Body.
- **Zero hardcoded domain priors & symmetrical repository alignment**: `om-ext-embodied` supplies neutral mechanisms (safety lock, hysteresis, escalation gates, dynamic decision axes, schema-validated passthrough params) and lets each Body/Cerebellum/Operator explicitly declare its own policies. Module layout, public facades (`EmbodiedManager`, `EmbodiedRuntimeConfig`, `EmbodiedControlClient`, `EmbodiedLayout`, `EmbodiedVault`), Control RPC verbs, and full-word identifiers align symmetrically with existing first-party extensions (`browser`, `mcp`, `memory`, `scheduler`, `workspace`).

Full architecture diagrams, symmetrical module tree, wire envelopes, state machine, and mock verification plan live in [docs/research/embodied/design-draft.md](../research/embodied/design-draft.md).

Non-goals:
- Implementing a specific game or robot Body Adapter inside this extension crate.
- Adding Body or Cerebellum planes/loops into `crates/kernel`, `crates/gateway`, or `apps/server`.
- Training bespoke Brain models or embedding local GPU inference engines inside `oms` or `oms-ext-embodied`.
- Bypassing `Foreground` for human conversation or duplicating `extensions/memory`, `extensions/scheduler`, or `extensions/realtime`.

## Contract

1. **Manifest, Storage, Least-Privilege Permissions & Deployment Symmetry ([Spec 0015](0015-declarative-extension-configuration.md), [Spec 0018](0018-symmetric-extension-authorization.md))**:
   - `extensions/embodied/extension.toml` declares `id = "embodied"`, `protocol = "om-ext/0-alpha"`, `upcalls = ["capability", "hook", "control", "signal", "skill"]`, `hook_points = ["before_infer"]`, `control_provide = ["embodied"]`, `signal_emit = ["embodied"]`, and strictly minimal `syscalls = ["storage", "secrets", "bot_control"]` (no `timeline_submit`, `timeline_read`, `inference`, or `prompt`).
   - Persists lightweight Body/Cerebellum registry metadata in O-Machine's scoped `StateStore` (`ext:embodied:*` via `state.*`, requiring zero kernel DB migrations and automatically covered by `oms backup / restore`) and stores Cerebellum API keys and Body token hashes in an isolated `0600` HKDF+AEAD `EmbodiedVault`.
   - Runs identically under `oms ExtensionHost` or standalone/sidecar `PlaneAccess::EXTENSION` (`[[extensions.external]]`), with `host` (`oms-ext-embodied`) / `client` (`om-embodied`) feature split, `[lib] test = false`, `unsafe_code = "forbid"`, centralized `OMACHINE_EMBODIED_*` env registry, and `pub(crate)` internal traits (`CerebellumDriver`, `BodyTransport`, `SessionCoordinator`).
2. **Brain-Cerebellum Coordination Mechanisms (`session/`)**:
   - **Exclusive Body Lease & Explicit Safety Lock**: `1 Body -> at most 1 Bot` write lease (`1 Bot -> N Bodies`, optional `body_id` when 1 Body bound). Safety lock (`SafetyLocked <-> ReadyIdle`) is enforced whenever the Body declares `require_safety_unlock = true` in `body.handshake` or the operator overrides it; `Signal::BotStatusChanged { status: Closed }` and `Signal::TokenRevoked` deterministically stop and release affected sessions.
   - **Monotonic `directive_revision` & Domain-Neutral `Directive`**: Each `set_directive` / `stop` increments `directive_revision: u64`; stale remote Cerebellum responses (`response.directive_revision < current_revision`) are dropped unconditionally. `Directive` carries strictly `{ intent, rules[], params, cerebellum_override?, ttl_secs? }` (optional `params` validated against Body-declared `directive_params_schema`).
   - **Single In-Flight Backpressure & Configurable Hysteresis**: At most one in-flight remote Cerebellum request per Body with Latest-Wins frame replacement and negotiated `max_rate_hz`. Action switching respects `active_execution.{interruptible, elapsed_ms}`, configurable `switch_margin`/`min_commit_ms`, and Body-declared `preempt_hysteresis` flags without hardcoded genre categories.
   - **S1/S2 Arbitration & Human Override**: Brain calls to Body domain tools suspend normal Cerebellum output while retaining emergency monitoring; `Emergency` events cancel active tool `CancelToken`s immediately. Human kill-switch or `realtime` Floor Control takeover transitions immediately to `PausedByHuman`.
   - **Three-Gate Configurable `EscalationGate` & `SessionRecorder`**: Wakes the bound Bot via idempotent `bot.talk` using open `{ code, urgency, halt_cerebellum }` upon (1) debounced Cerebellum escalation, (2) configurable low-confidence/high-entropy or `stalled` detection, or (3) direct Body hard events. Maintains an in-memory ring buffer (`embodied.session.trace`) for deterministic replay/debugging.
   - **KV-Cache-Safe `BeforeInfer` & Prompt-Injection Boundary**: `hook_id = "embodied_state"` runs in `< 1 ms`, returns empty for `Foreground` and unbound Bots, and injects `<= 2 KiB` into `Zone 3A` wrapped in `<untrusted_body_telemetry body="...">` bounds; media frames flow on demand via `blob_bridge.rs` to `/v1/blobs` as `Part::Blob` ([ADR 0014](../decisions/0014-multimodal-media-pipeline-and-context-lifecycle.md)).
3. **Remote API-First `CerebellumRegistry` & `cerebellum/driver/`**:
   - Manages named remote Cerebellum endpoints (`djev_evaluate` with dynamic Body-declared `decision_axes`, `openai_structured`, `action_chunk` with optional RTC frozen prefix and `stop_probability`, and `http_custom`) via symmetrical `embodied.cerebellum.{list, get, upsert, remove, test}` Control RPCs and `om embodied cerebellum`.
   - Supports optional stateful remote sessions (`session_id` + `reset`), strict handshake compatibility checks (`action_mode`, `supports_vision`, `action_space_id`), routing precedence (`Directive.cerebellum_override -> Body binding -> mode default -> fallback_id`), and circuit-breaker fallback.
4. **Domain-Agnostic Body Protocol (`om-body/0-alpha`) & `body/transport/`**:
   - Transports: `ReverseWsTransport` (primary for NAT-behind robots/clients, Text JSON + zero-Base64 Binary media frames `OMBF` via `MediaFrameCodec`), `StdioTransport` (local managed subprocesses), and optional `ForwardWsTransport`.
   - Six atomic primitives using full domain field names (`sequence`, `timestamp_ms`, `directive_revision`, `media_streams`, `stream_id`): `body.handshake`, atomic same-tick `body.perception` (push) / `body.sense` (pull) unifying `summary_text`, `state`, named `tensors`, Binary `frames`, read-only `cues`, `active_execution`, and discrete `options`, `body.execute` (monotonic `sequence` + `valid_until_ms`), `body.stop`, `body.invoke_tool`, and `body.event`.
   - Symmetrical Control Plane RPCs: `embodied.body.{list, get, upsert, remove, bind_cerebellum, token_create, token_revoke, unlock, lock}`, `embodied.session.{list, inspect, trace, detach, emergency_stop}`, and `embodied.status`.
5. **Minimal Bot Capability Surface & Dynamic Per-Body Tool Groups ([Spec 0020](0020-semantic-capability-error-architecture.md))**:
   - Base `embodied` group (`AgentExposure::Bot`, `"additionalProperties": false`): `list_bodies`, `attach`, `detach`, `set_directive`, `stop`, `observe`.
   - Body `domain_tools` register dynamically via `BodyRegistry` as isolated per-Body `CapabilityGroup`s (`ext_embodied_b_<slug>__*`) gaining kernel `jsonschema` validation and `BotPolicy` scoping, protected by a configurable disconnect grace window (`300s` default) returning `[temporarily_unavailable]` instead of thrashing Prompt KV-Caches.

## Plan

1. Review [docs/research/embodied/design-draft.md](../research/embodied/design-draft.md) (v3) to confirm final sign-off on the symmetrical layout and wire contracts.
2. Record the MADR decision in `docs/decisions/` and promote this draft to a numbered Approved spec.
3. Implement `extensions/embodied` (`om-ext-embodied`) core runtime (`cerebellum/`, `body/`, `session/`, `vault.rs`, `blob_bridge.rs`, `handler.rs`, `client.rs`, `cli/`, `bin/`) inside this isolated worktree.
4. Verify all coordination, safety, backpressure, fault-injection, binary framing, and dynamic-tool invariants with deterministic Mock Body and Mock Cerebellum integration suites before building any external Body Adapter.

## Verification

- Governance & doc gates on draft stage: `node scripts/run-gates.mjs`
- Post-implementation (planned):
  - `cargo fmt --all -- --check`
  - `cargo clippy --workspace --all-targets --all-features -- -D warnings`
  - Feature-isolated clippy for `om-ext-embodied` (`host` and `client`)
  - `cargo test --workspace --all-features` covering `directive_revision` staleness drop, single in-flight Latest-Wins backpressure, hysteresis & `preempt_hysteresis`, `require_safety_unlock` safety lock & `PausedByHuman`, dynamic `CapabilityGroup` grace-window & `jsonschema` enforcement, S1/S2 emergency preemption, untrusted telemetry wrapping, multi-Cerebellum routing/fallback/`none` mode, `OMBF` binary media framing, and `BotStatus::Closed` / `TokenRevoked` teardown.

## Evidence

Pending approval and implementation. Design discussion baseline (v3): [docs/research/embodied/design-draft.md](../research/embodied/design-draft.md).
