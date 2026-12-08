# Universal Real-Time Embodied Dual-Brain Extension (`extensions/embodied`)

Artifact-Version: 1
Status: Implemented

## Intent

Provide a domain-neutral, first-party hot-pluggable real-time embodiment runtime extension (`extensions/embodied`, package `om-ext-embodied`: `extension.toml` + `oms-ext-embodied` + `om-embodied`) over O-Machine's existing `om-ext/0-alpha` `ExtensionPlane` (`WS /v1/extension`, [ADR 0022](../decisions/0022-embodied-extension-architecture.md)) with **zero modifications to `crates/*`, `apps/server`, or `apps/cli`**.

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
   - Declares a host-managed `[config]` section (`schema_version = 1`, `reload = "hot"`, `test_action = "embodied.test_config"`) with zero unsatisfied required fields (immediate start on `om ext install embodied`, hot-reloaded via `on_config_changed`), covering reverse WebSocket bind address, disconnect grace window, default hysteresis/escalation/circuit-breaker/trace knobs, and per-Body tool quota caps.
   - Persists lightweight Body/Cerebellum registry metadata in O-Machine's scoped `StateStore` (`ext:embodied:*` via `state.*`, requiring zero kernel DB migrations and automatically covered by `oms backup / restore`) and stores Cerebellum API keys and salted SHA-256 Body token hashes in an isolated `0600` HKDF+AEAD `EmbodiedVault`.
   - Runs identically under `oms ExtensionHost` or standalone/sidecar `PlaneAccess::EXTENSION` (`[[extensions.external]]`), with `host` (`oms-ext-embodied`) / `client` (`om-embodied`) feature split, `[lib] test = false`, `unsafe_code = "forbid"`, zero `kernel`/`gateway`/`axum` production dependencies, centralized `OMACHINE_EMBODIED_*` env registry, and `pub(crate)` internal traits (`CerebellumDriver`, `BodyTransport`, `SessionCoordinator`).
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
   - Symmetrical Control Plane RPCs: `embodied.body.{list, get, upsert, remove, bind_cerebellum, token_create, token_revoke, unlock, lock}`, `embodied.session.{list, inspect, trace, detach, emergency_stop}`, `embodied.status`, and `embodied.test_config`.
5. **Minimal Bot Capability Surface & Dynamic Per-Body Tool Groups ([Spec 0020](0020-semantic-capability-error-architecture.md))**:
   - Base `body` group (`ext_embodied_body__*`, `AgentExposure::Bot`, `"additionalProperties": false`): `list_bodies`, `attach`, `detach`, `set_directive`, `stop`, `observe`.
   - Body `domain_tools` register dynamically via `BodyRegistry` as isolated per-Body `CapabilityGroup`s (`ext_embodied_b_<slug>__*`) gaining kernel `jsonschema` validation and `BotPolicy` scoping, protected by a configurable disconnect grace window (`300s` default) returning `[temporarily_unavailable]` instead of thrashing Prompt KV-Caches.

## Plan

1. Record [ADR 0022](../decisions/0022-embodied-extension-architecture.md) and promote this spec to `0023-embodied-extension.md` (`Status: Approved`).
2. Implement `extensions/embodied` (`om-ext-embodied`) core contracts, config, env, layout, `EmbodiedVault`, `BlobBridge`, and `HostPort`.
3. Implement `cerebellum/` (`CerebellumRegistry` + `DjevDriver`, `OpenAiStructuredDriver`, `ActionChunkDriver`, `CustomHttpDriver`), `body/` (`BodyRegistry` + `ReverseWsTransport`, `ForwardWsTransport`, `StdioTransport`, `MediaFrameCodec`), and `session/` (`SessionCoordinator`, `control_loop`, `HysteresisEvaluator`, `EscalationGate`, `SessionRecorder`).
4. Wire `EmbodiedManager`, `ExtensionHandler`, `EmbodiedControlClient`, `om-embodied` CLI, and `oms-ext-embodied` / `om-embodied` binaries.
5. Verify with modular unit tests, real loopback `GatewayServer` + Mock Body + Mock Cerebellum integration tests, live end-to-end DeepSeek API validation, bundle packaging, and full workspace lint/test/governance gates before promoting ADR 0022 to `Accepted` and this spec to `Implemented`.

## Verification

- `node scripts/run-gates.mjs`
- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo clippy -p om-ext-embodied --no-default-features --features host --all-targets -- -D warnings`
- `cargo clippy -p om-ext-embodied --no-default-features --features client --all-targets -- -D warnings`
- `cargo test --workspace --all-features`
- `cargo tree -p om-ext-embodied --edges normal | grep -E "kernel|axum"` (empty; `gateway` appears only transitively as client-only transport inside `sdk`)
- `cargo tree -p o-machine-server --edges normal | grep "embodied"` (empty)
- Integration & acceptance scenarios covering:
  1. `directive_revision` staleness drop (late remote Cerebellum response dropped after `stop` / new `set_directive`).
  2. Single in-flight backpressure + Latest-Wins (high-rate Body perception with slow Cerebellum RTT, zero queue lag).
  3. Hysteresis (`switch_margin`, `min_commit_ms`, `active_execution.interruptible`) and Body-declared `preempt_hysteresis`.
  4. `require_safety_unlock = true/false` safety lock lifecycle (`SafetyLocked <-> ReadyIdle`), human kill-switch `PausedByHuman`, and recovery.
  5. Option A dynamic per-Body `CapabilityGroup` registration, disconnect grace window (`[temporarily_unavailable]` without unregistering), expiry cleanup, and kernel `jsonschema` pre-validation.
  6. S1/S2 arbitration: normal S1 pauses during Brain domain tool execution while `Emergency` cancels the tool `CancelToken` and wakes Bot with `Priority::Urgent`.
  7. Untrusted external Body text truncation and `<untrusted_body_telemetry body="...">` boundary wrapping in `BeforeInfer` (`< 1 ms`, empty for `Foreground`/unbound Bots).
  8. Multi-Cerebellum routing (`Directive.cerebellum_override -> Body binding -> mode default -> fallback_id`), compatibility validation, circuit-breaker failover, stateful `session_id` reset, and `cerebellum = none` Brain-only mode.
  9. `OMBF` Binary media frames correlated with `body.perception` and uploaded via `blob_bridge.rs` to `/v1/blobs` as `Part::Blob`.
  10. `Signal::BotStatusChanged { status: Closed }` and `Signal::TokenRevoked` deterministic teardown, plus `StdioTransport` managed subprocess lifecycle and `om-embodied` CLI round-trips.

## Evidence

- Implementation crate & manifest: [extensions/embodied/Cargo.toml](../../extensions/embodied/Cargo.toml), [extensions/embodied/extension.toml](../../extensions/embodied/extension.toml), [extensions/embodied/src/lib.rs](../../extensions/embodied/src/lib.rs), [extensions/embodied/src/handler.rs](../../extensions/embodied/src/handler.rs), [extensions/embodied/src/client.rs](../../extensions/embodied/src/client.rs), [extensions/embodied/src/vault.rs](../../extensions/embodied/src/vault.rs), [extensions/embodied/src/cerebellum/registry.rs](../../extensions/embodied/src/cerebellum/registry.rs), [extensions/embodied/src/body/registry.rs](../../extensions/embodied/src/body/registry.rs), [extensions/embodied/src/session/mod.rs](../../extensions/embodied/src/session/mod.rs), [extensions/embodied/src/session/control_loop.rs](../../extensions/embodied/src/session/control_loop.rs), and release packaging in [.github/workflows/release.yml](../../.github/workflows/release.yml).
- Modular unit suite (9 tests): [extensions/embodied/tests/unit/main.rs](../../extensions/embodied/tests/unit/main.rs) covering manifest least-privilege & zero-required config, identifier/group-slug collision safety, runtime config hot-reload, `<untrusted_body_telemetry>` sanitization, `EmbodiedVault` AEAD & salted SHA-256 token verification, `OMBF` binary frame codec round-trips, CLI UI rendering, and `clap::Command::debug_assert()` conflict checking.
- Real loopback `GatewayServer` integration suite (7 multi-step scenarios): [extensions/embodied/tests/integration/scenarios.rs](../../extensions/embodied/tests/integration/scenarios.rs) covering stale `directive_revision` drop, Latest-Wins single-in-flight backpressure, hysteresis + `preempt_hysteresis`, `require_safety_unlock` & human kill-switch + `realtime.floor.*`, Option-A dynamic per-Body `CapabilityGroup`s + disconnect grace window + `Emergency` tool `CancelToken` preemption + `< 1 ms` `BeforeInfer`, multi-Cerebellum routing/failover/stateful `/reset`/`cerebellum = none`, `OMBF` `/v1/blobs` bridging + `BotStatus::Closed` + `StdioTransport` subprocess, `directive_params_schema` + `Foreground` isolation + `Signal::TokenRevoked` + `om-embodied` CLI dispatch, normal domain tool `ToolLeaseGuard` S1 resumption + live `ActionChunk` RTC `rtc_frozen_prefix` handoff + `ForwardWsTransport` outbound connector.
- Live end-to-end real-machine acceptance (`oms` + `om` + packed `om-ext-embodied` bundle via [scripts/build-extension-bundle.mjs](../../scripts/build-extension-bundle.mjs) + official DeepSeek API): hot-installed & `--replace` hot-upgraded `embodied` with durable `StateStore` & `EmbodiedVault`, verified live `ws_listen_addr` hot-rebind, verified live `deepseek-chat` `openai_structured` Cerebellum probe (`589 ms`) and real dual-brain mission (`deepseek/deepseek-flash` specialist Bot calling Body-synced `rover-ops` skill, dynamic `ext_embodied_b_rover_alpha__analyze_sample`, `set_directive`, 7 live remote DeepSeek Cerebellum ticks at `447–1125 ms` selecting `move_to_crater` + dynamic `speed=slow` driving `distance_m: 0 -> 14m`, two `observe(include_media=true)` binary `OMBF` PNG `/v1/blobs` round-trips, `stop`, `detach`, and operator `emergency_hold` kill-switch), plus `oms doctor` (`10/10` pass) and `oms backup` inclusion of `extensions/embodied/data/{embodied.vault,master.key}`.
- Zero modifications to `crates/*`, `apps/server`, or `apps/cli`; verified `cargo tree` isolation (`om-ext-embodied` has zero `kernel`/`axum` normal deps and zero direct `gateway` dep, and `o-machine-server` has zero `embodied` deps). Design blueprint: [docs/research/embodied/design-draft.md](../research/embodied/design-draft.md).
