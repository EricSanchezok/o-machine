# Universal Real-Time Embodied Dual-Brain Extension (`extensions/embodied`)

Artifact-Version: 1
Status: Draft

## Intent

Provide a domain-neutral, first-party hot-pluggable real-time embodiment extension (`extensions/embodied`, package `om-ext-embodied`: `extension.toml` + `oms-ext-embodied` + `om-embodied`) over O-Machine's existing `om-ext/0-alpha` `ExtensionPlane` (`WS /v1/extension`) with **zero modifications to `crates/*`, `apps/server`, or `apps/cli`**.

The extension separates slow semantic deliberation from fast closed-loop real-time action across arbitrary games, simulations, and physical robots:

- **Brain (System 2)**: Standard O-Machine specialist `Bot` running on core's existing `bot_model` (general frontier LLM). Responsible for intent understanding, long-horizon planning, natural-language `Directive` authoring, deliberate domain tools, and failure recovery.
- **Cerebellum (System 1)**: Pluggable, **100% remote API-driven** fast policy backends managed inside `om-ext-embodied` (`CerebellumRegistry`), supporting multiple named models routed per Body or per task at realistic network frequencies (`1–20 Hz`), with zero bundled local model inference engines.
- **Spinal Cord & Physical Body (System 0)**: External **Body Adapters** (e.g., Minecraft Mod/Mineflayer, other games, ROS2 robots) connected through a minimal domain-agnostic **Body Protocol**, retaining high-frequency motor execution (`20–1000 Hz`) and local physical safety/dead-man watchdogs strictly inside the Body.

Full architecture rationale, state machines, wire examples, cross-body verification, and open design trade-offs live in [docs/research/embodied/design-draft.md](../research/embodied/design-draft.md).

Non-goals:
- Training or fine-tuning bespoke embodied Brain models or embedding local GPU inference engines inside `oms` or `oms-ext-embodied`.
- Hardcoding Minecraft-specific or single-robot business logic inside `om-ext-embodied`.
- Duplicating `extensions/memory` (long-term memory), `extensions/scheduler` (cron/sleep/wake), or `extensions/realtime` (WebRTC/LiveKit UDP media transport).
- Moving hard real-time (`100–1000 Hz`) safety interlocks or servo loops into cloud RPCs.

## Contract

1. **Manifest, Least-Privilege Permissions & Deployment Symmetry ([Spec 0015](0015-declarative-extension-configuration.md), [Spec 0018](0018-symmetric-extension-authorization.md))**:
   - `extensions/embodied/extension.toml` declares `id = "embodied"`, `protocol = "om-ext/0-alpha"`, `upcalls = ["capability", "hook", "control", "signal", "skill"]`, `hook_points = ["before_infer"]`, `control_provide = ["embodied"]`, `signal_emit = ["embodied"]`, and `syscalls = ["storage", "secrets", "bot_control", "timeline_submit"]`.
   - Runs identically under `oms ExtensionHost` or standalone/sidecar `PlaneAccess::EXTENSION` (`[[extensions.external]]`), with `host` (`oms-ext-embodied`) and `client` (`om-embodied`) feature split, `[lib] test = false`, `unsafe_code = "forbid"`, and centralized `OMACHINE_EMBODIED_*` env registry.
2. **Brain-Cerebellum Coordination & Session Arbitration**:
   - **Exclusive Body Lease**: One Body binds to at most one `BotId` at a time (`ctx.bot_id()`); `Signal::BotStatusChanged { status: Closed }` deterministically stops and detaches owned Bodies.
   - **Monotonic Directive Versioning (`directive_rev`)**: Every `set_directive` or `stop` increments `directive_rev: u64`; stale in-flight remote Cerebellum responses carrying an older `directive_rev` are dropped unconditionally.
   - **System-1 / System-2 Arbitration**: Deliberate Brain domain tool invocations pause normal Cerebellum actuation while preserving emergency monitoring and S0 safety preemption; human kill-switch or `realtime` Floor Control takeover transitions immediately to `PausedByHuman`.
   - **Three-Gate Escalation (`EscalationGate`)**: Wakes the bound Bot via idempotent `bot.talk` (`Priority::Urgent` for emergencies; `High`/`Normal` otherwise) strictly upon (1) debounced Cerebellum `escalation.kind != none`, (2) consecutive low-confidence / high-entropy or physical-stall detection, or (3) direct Body hard events.
   - **Dual-Path Human Utterances**: Live human utterances from a Body enter the next Cerebellum tick immediately (fast path) while forwarding asynchronously to the Brain/Channel (slow path).
   - **KV-Cache-Safe `BeforeInfer` Injection**: `hook_id = "embodied_state"` reads in-memory state in `< 1 ms`, returns empty for `Foreground` and unbound Bots, and injects `<= 2 KiB` structured status into `Zone 3A` for bound Bots; multimodal frames flow on demand as `Part::Blob` via `/v1/blobs` ([ADR 0014](../decisions/0014-multimodal-media-pipeline-and-context-lifecycle.md)).
3. **Remote API-First `CerebellumRegistry` & `CerebellumDriver` Interface**:
   - Manages multiple named Cerebellum endpoints (`id`, `protocol`, `endpoint`, `model?`, encrypted `auth_secret_ref`, `supported_modes`, `supports_vision`, `timeout_ms`, `target_hz`, `fallback_id`) via `embodied.cerebellum.*` Control RPCs and `om-embodied cerebellum`.
   - Supports three orthogonal policy paradigms over remote HTTP/WS: `DiscreteChoice` (`djev_evaluate` / NanoJev `POST /api/evaluate` with prefix caching and full probability distributions), `StructuredCommand` (`openai_structured` low-latency JSON), and `ActionChunk` (`vla_action_chunk` with optional RTC prefix freezing and stop probability), plus `http_custom`.
   - Resolves routing in order: `Directive.cerebellum_override` -> per-Body binding -> mode default -> `fallback_id`, enforcing single in-flight request per Body, strict mode compatibility checks, and circuit-breaker fallback.
4. **Domain-Agnostic Body Protocol (`om-body/0-alpha`)**:
   - Exposes 7 domain-neutral primitives over authenticated WebSocket / local IPC (`body.handshake`, `body.observe`, `body.options`, `body.execute`, `body.stop`, `body.invoke_tool`, `body.event`) with latest-wins monotonic `seq` + `valid_until_ms` staleness rejection for high-frequency state/actions and mandatory local `safety_watchdog_ms` dead-man braking inside every Body.
   - Supports both `discrete_choice` dynamic candidate pools (`CandidateOption`) and `action_chunk` continuous/input arrays without game- or robot-specific schema fields.
5. **Minimal Bot Capability Surface & Semantic Errors ([Spec 0020](0020-semantic-capability-error-architecture.md))**:
   - All capability schemas declare `"additionalProperties": false` and return lossless `Result<CapabilityOutput, ExtensionHandlerError>`.
   - Base `embodied` group (`AgentExposure::Bot`): `list_bodies`, `attach`, `detach`, `set_directive`, `stop`, `observe`, plus Body domain tool dispatch (final exposure style — dynamic per-Body `CapabilityGroup` vs unified `body_tool` — to be finalized from [design-draft.md](../research/embodied/design-draft.md) Section 6).

## Plan

1. Review and resolve the 5 open design decisions in [docs/research/embodied/design-draft.md](../research/embodied/design-draft.md) with the user (domain tool exposure, Body binary framing, utterance routing, multi-Body binding, and Minecraft Body #1 stack).
2. Record the MADR decision in `docs/decisions/` and promote this draft to a numbered Approved spec.
3. Implement `extensions/embodied` (`om-ext-embodied`) core runtime, `CerebellumRegistry` (`djev_evaluate` + `openai_structured` + `vla_action_chunk`), Body Protocol server, and mock-Body integration suites inside this isolated worktree.
4. Implement Body Adapter #1 (Minecraft) in its chosen stack and run live end-to-end co-play verification.

## Verification

- Governance & doc gates on draft stage: `node scripts/run-gates.mjs`
- Post-implementation (planned):
  - `cargo fmt --all -- --check`
  - `cargo clippy --workspace --all-targets --all-features -- -D warnings`
  - Feature-isolated clippy for `om-ext-embodied` (`host` and `client`)
  - `cargo test --workspace --all-features` (including mock-Body unit/integration suites covering `directive_rev` staleness drop, S1/S2 emergency preemption, escalation confidence/entropy gating, multi-Cerebellum hot swap & fallback, and `BotStatus::Closed` cleanup)
  - Live end-to-end validation with Minecraft Body Adapter #1

## Evidence

Pending approval and implementation. Design discussion baseline: [docs/research/embodied/design-draft.md](../research/embodied/design-draft.md).
