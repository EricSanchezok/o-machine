# 0025 — Standalone `extensions/embodied` Architecture: Remote API-First Cerebellum Registry, Domain-Agnostic Body Protocol (`om-body/0-alpha`), Dynamic Per-Body Capability Groups, and Zero-Prior Dual-Brain Coordination

## Status

Accepted
Class: architecture

## Context and Problem Statement

O-Machine provides a cloud-authoritative Rust microkernel with three-timeline event isolation (`Timeline::Foreground`, `Timeline::Bot`, `Timeline::Channel`), persistent zero-RAM-idle specialist `Bot`s running on core `bot_model`, a multimodal media pipeline (`Part::Blob`, [0014](0014-multimodal-media-pipeline-and-context-lifecycle.md)), a unified `ExtensionPlane` (`WS /v1/extension`, [0008](0008-extension-plane-and-hot-plug-architecture.md)), tri-channel `SignalBus` ([0011](0011-unified-signal-bus-and-inter-extension-pubsub.md)), declarative hot-reloadable `[config]` ([0012](0012-declarative-extension-configuration-and-lifecycle.md)), symmetric least-privilege authorization across supervised subprocesses and edge sidecars ([0017](0017-symmetric-extension-authorization-and-external-sidecars.md)), passive tape append & `Signal::TokenRevoked` ([0018](0018-passive-event-append-and-token-revocation-signals.md)), and semantic capability errors with kernel-compiled `jsonschema` pre-validation ([0019](0019-semantic-capability-error-architecture.md)).

Giving O-Machine real-time embodiment across heterogeneous virtual and physical bodies (video game clients, 3D simulators, robotic arms, wheeled or humanoid robots) surfaces five architectural tensions that neither raw tool-calling LLMs nor bespoke single-domain adapters solve cleanly:

1. **System-2 latency vs. real-time System-1 control**: General frontier LLMs (O-Machine's `Bot` / `bot_model`) excel at open-ended intent comprehension, planning, precise low-frequency domain operations, and failure reflection (`0.2–2 Hz`), but cannot sustain continuous physical responsiveness (`1–20 Hz` remote policy ticks over `20–1000 Hz` local actuators) or avoid action thrashing without an asynchronous System-1 Cerebellum loop.
2. **Kernel purity & edge deployment vs. real-time media/control planes**: Adding a 4th real-time Body/Cerebellum plane into `crates/kernel` or `oms` would violate the pure in-memory microkernel boundary ([0004](0004-microkernel-v1-baseline.md), [0008](0008-extension-plane-and-hot-plug-architecture.md)), force non-embodied users to carry real-time protocol churn, and prevent running the coordinator as a LAN edge sidecar right next to a game PC or robot controller (`< 1 ms` Body hop).
3. **Rapidly evolving Cerebellum models**: Unlike the general Brain (`bot_model`), System-1 policies (discrete evaluators such as NanoJev/`DJev-serve`, ultra-low-latency structured LLMs, and continuous Vision-Language-Action chunking models such as SmolVLA, π0.5, GR00T, GameDojo, NitroGen) evolve rapidly and are deployed remotely on heterogeneous GPU infrastructure. Embedding local inference runtimes or coupling to one Cerebellum protocol locks out future VLA APIs.
4. **"Extension of an Extension" external Body ecosystem without domain priors**: Third-party Body Adapters live in external repositories and languages (Java/TypeScript game mods, Python simulators, ROS 2/C++ robot controllers). Hardcoding domain categories (e.g., `virtual_game` vs `physical_robot`, game postures, robot joint layouts, or automatic safety assumptions) leaks fragile priors into the runtime, whereas exposing high-frequency micro-actions as Brain tools destroys latency and bloats LLM prompts.
5. **Single-mind continuity (`Foreground`) & tool-surface safety**: Allowing an embodied extension to open a parallel chat channel bypassing `Foreground` fractures O-Machine's single-mind identity, while wrapping arbitrary Body domain tools inside one untyped `body_tool(name, args)` pocket tool bypasses kernel `jsonschema` validation ([0019](0019-semantic-capability-error-architecture.md)) and `BotPolicy` scoping.

## Decision Drivers

- **Zero kernel, server, or CLI changes**: Ship strictly as a first-party hot-pluggable extension (`extensions/embodied`, package `om-ext-embodied`: `extension.toml` + `oms-ext-embodied` + `om-embodied`) on `crates/sdk`, using `storage`, `secrets`, and `bot_control` syscalls only — zero modifications to `crates/*`, `apps/server`, or `apps/cli`.
- **Single-mind preservation**: Keep 100% of human-to-AI dialogue strictly on `Timeline::Foreground`; never request `SyscallScope::TimelineSubmit`, `TimelineRead`, `Inference`, or `Prompt`. Treat ambient Body text/audio strictly as read-only sensory `cues` for fast physical reactions.
- **100% remote API-first, multi-model `CerebellumRegistry`**: Never bundle local model weights or GPU inference engines; support multiple named remote Cerebellums routed per Body and per `Directive` at realistic `1–20 Hz` network cadences, plus `cerebellum = none` Brain-only operation.
- **Mechanism, not policy**: Provide domain-neutral coordination mechanisms (explicit `require_safety_unlock` safety lock, monotonic `directive_revision`, single in-flight Latest-Wins backpressure, configurable hysteresis with `preempt_hysteresis`, three-gate `EscalationGate`, `SessionRecorder`, and `<untrusted_body_telemetry>` prompt-injection boundaries) while letting each Body/Cerebellum/Operator explicitly declare its own policies, schemas, `decision_axes`, and `escalation_codes`.
- **Ecosystem parity ("Extension of an Extension")**: Mirror `extensions/mcp`'s install model (`om ext install embodied` installs the single `oms` extension; external Bodies register and connect via `om embodied`, storing lightweight registry metadata in scoped `StateStore` `ext:embodied:*` and credentials/token hashes in a `0600` HKDF+AEAD `EmbodiedVault`).
- **Symmetrical architecture & KV-cache stability**: Align crate layering (`host`/`client` features, `[lib] test = false`, `unsafe_code = "forbid"`, zero `kernel`/`gateway`/`axum` production deps, `OMACHINE_EMBODIED_*` env registry), full-word public/wire identifiers, and dynamic per-Body `CapabilityGroup`s protected by a disconnect grace window.

## Considered Options

1. **Standalone `extensions/embodied` (`om-ext-embodied`) with 100% remote multi-model `CerebellumRegistry`, domain-agnostic atomic `om-body/0-alpha` Body Protocol (Reverse WS + Binary `OMBF` / `stdio` / Forward WS), dynamic per-Body `CapabilityGroup`s with disconnect grace window, and strict `Foreground`-only dialogue** (Chosen)
2. **Add a 4th `EmbodiedPlane` / Body-Cerebellum control loop directly inside `crates/kernel` and `apps/server`**
3. **Bundle local Cerebellum inference runtimes (ONNX / llama.cpp / PyTorch FFI) inside `oms-ext-embodied` and hardcode domain profiles (`virtual_game` / `physical_robot`)**
4. **Expose all Body domain tools through a single generic `body_tool(body_id, tool_name, args)` pocket tool instead of dynamic per-Body `CapabilityGroup`s**
5. **Allow `om-ext-embodied` to request `timeline_submit` and act as a direct conversational channel for Body text/voice chat**

## Decision Outcome

Chosen option: **Option 1** — implement `extensions/embodied` (`om-ext-embodied`: `extension.toml` + `oms-ext-embodied` + `om-embodied`) as a zero-kernel, domain-neutral System-2/System-1 real-time embodiment orchestrator with five interlocking architectural commitments:

1. **Three-Subsystem Symmetrical Runtime (`cerebellum/`, `body/`, `session/`) with Minimal Permissions & Zero Kernel Changes**:
   - Declares `schema_version = 2`, `package = "omachine/embodied"`, `protocol = "om-ext/1"`, `api_level = 1`, `[contracts] provides = ["embodied@1.0", "signal:embodied@1.0"]`, `upcalls = ["capability", "hook", "control", "signal", "skill"]`, `hook_points = ["before_infer"]`, `control_provide = ["$self"]` (typed `ControlServiceSpec.interface = embodied@1.0` with 24 schema-annotated `<namespace>.*` Control RPCs, 7 schema-annotated `<namespace>.*` custom signals carrying `SignalContract` `signal:embodied@1.0`, and 3-tier Cross-Extension ACL: `ReadOnly`, `SafetyTighten`, `OperatorOnly`), `signal_emit = ["$self"]`, and strictly minimal `syscalls = ["storage", "secrets", "bot_control"]` (omitting `timeline_submit`, `timeline_read`, `inference`, and `prompt`).
   - Persists Body and Cerebellum registry metadata in O-Machine's scoped `StateStore` (`ext:embodied:*` via `state.*`, automatically included in `oms backup`/`restore` with zero SQLite migrations) and keeps Cerebellum API keys and salted SHA-256 Body Bearer token hashes in an isolated `0600` HKDF-SHA256 + XChaCha20-Poly1305 `EmbodiedVault` inside `OMACHINE_EXT_DATA_DIR`.
   - Deploys identically under `oms ExtensionHost` (cloud) or multi-instance standalone/edge sidecar (`[[extensions.external]]`, [0017](0017-symmetric-extension-authorization-and-external-sidecars.md)) via `proto::resolve_extension_control_namespace`, `--control-namespace`/`--no-control-namespace`, dynamic `<ns>.*` signal routing, and causal zero-`clap` `ext-client` `EmbodiedControlHandle<'a, T>` so Body <-> Coordinator latency can stay `< 1 ms` on a robot or gaming LAN across multiple concurrent edge nodes.
2. **100% Remote API-First `CerebellumRegistry` with Four Protocol Drivers**:
   - Supports multiple named remote Cerebellums persisted in `StateStore` and routed by `Directive.cerebellum_override -> Body binding -> ActionMode default -> fallback_id`, plus `cerebellum = none` Brain-only operation.
   - Ships four `pub(crate)` `CerebellumDriver` implementations: `DjevDriver` (`djev_evaluate` with dynamic data-driven questions from Body `options`, `decision_axes[]`, and `escalation_codes`, natively supporting official TypeSafe AI SystemOne `/v1/systemone`, OpenRouter Decisions `/api/alpha/decisions`, and self-hosted `DJev-serve`/`NanoJev` `/api/evaluate`), `OpenAiChatDriver` (`open_ai_chat` supporting `structured_command` and `discrete_choice` with strict JSON output), `ActionChunkDriver` (`action_chunk` supporting multi-view media frames, named numerical `tensors`, optional RTC frozen prefix, `stop_probability`, and stateful `session_id` + `reset`), and `CustomHttpDriver` (`http_custom` passing canonical `CerebellumStepRequest`/`CerebellumStepResponse` verbatim).
   - Validates `action_mode`, `supports_vision`, and `action_space_id` compatibility at bind time and applies circuit-breaker failover when remote endpoints time out or fail repeatedly.
3. **Domain-Agnostic Atomic Body Protocol (`om-body/0-alpha`) & Zero-Base64 `OMBF` Binary Framing**:
   - Supports three `pub(crate)` transports: `ReverseWsTransport` (primary default over `tokio::net::TcpListener` + `tokio-tungstenite`, Bearer token authenticated on upgrade so NAT-behind robots and game clients dial out without port forwarding), `StdioTransport` (managed local subprocesses via `process-wrap`), and `ForwardWsTransport` (optional outbound WebSocket).
   - Uses hybrid framing (`MediaFrameCodec`): JSON Text Frames for all control/perception/action/tool/event messages, plus zero-Base64 Binary Frames (`magic = b"OMBF"`, `version = 1`, `media_kind`, `header_len`, JSON header, raw bytes) referenced by `frame_id` and streamed on demand via `blob_bridge.rs` to `/v1/blobs` both as `Part::Blob` for Bot `observe` ([0014](0014-multimodal-media-pipeline-and-context-lifecycle.md)) and as typed `EmbodiedSenseFrame { blob_id, .. }` from read-only `<ns>.body.sense` for browser-native `blob.presign` rendering.
   - Defines six atomic primitives using full domain field names (`sequence`, `timestamp_ms`, `directive_revision`, `media_streams`, `stream_id`): `body.handshake`, atomic same-tick `body.perception` (push) / `body.sense` (pull) unifying `summary_text`, `state`, `tensors`, `frames`, read-only `cues`, `active_execution`, and `options` (eliminating TOCTOU and double RTT), `body.execute` (monotonic `sequence` + `valid_until_ms`), `body.stop`, `body.invoke_tool` (with `body.tool_progress` and `body.tool_cancel`), and `body.event`.
4. **Domain-Neutral Dual-Brain Coordination Mechanisms (`session/`)**:
   - **Exclusive lease, `Bot.labels` coordinate projection & explicit safety lock**: `1 Body -> at most 1 Bot` atomic write lease in `SessionCoordinator` (`1 Bot -> N Bodies`), paired with single-key `LABEL_EMBODIED_BODY = "ext:embodied:body"` for `0 ms` `ctx.bot_labels()` target resolution and best-effort `bot.patch` lease projection (never bypassing the exclusive lock); `SafetyLocked <-> ReadyIdle` enforced whenever a Body declares `require_safety_unlock = true` or the operator overrides it; deterministic stop and release on `Signal::BotStatusChanged { status: Closed }` and `Signal::TokenRevoked`.
   - **Optimistic versioning, single in-flight backpressure, & configurable hysteresis**: Strictly monotonic `directive_revision` unconditionally drops stale remote Cerebellum replies; single in-flight per Body (`in-flight = 1`) with Latest-Wins perception replacement and negotiated `max_rate_hz` prevents queue buildup; configurable `switch_margin`, `min_commit_ms`, `active_execution.interruptible`, and Body-declared `preempt_hysteresis` prevent action thrashing without hardcoded genres.
   - **S1/S2 arbitration, three-gate `EscalationGate`, & `SessionRecorder`**: Brain domain-tool calls suspend normal S1 actions while retaining emergency monitoring (`Emergency` cancels active tool `CancelToken`s immediately); human kill-switch or `realtime` Floor Control signals enter `PausedByHuman`; `EscalationGate` wakes the bound Bot via idempotent `bot.talk` using open `{ code, urgency, halt_cerebellum }`; `SessionRecorder` retains a bounded in-memory ring buffer (`embodied.session.trace`).
   - **KV-cache-safe `BeforeInfer` & prompt-injection boundary**: `embodied_state` runs in `< 1 ms`, returns empty for `Foreground` and unbound Bots, and wraps all untrusted external Body text in bounded `<untrusted_body_telemetry body="...">` tags inside `Zone 3A`.
5. **Base Bot Capability Surface + Option A Dynamic Per-Body `CapabilityGroup`s**:
   - Base `body` group (`ext_embodied_body__*`, `AgentExposure::Bot`, `"additionalProperties": false`): `list_bodies`, `attach`, `detach`, `set_directive`, `stop`, `observe`.
   - Each Body's `domain_tools` register dynamically via `BodyRegistry` as an isolated `CapabilityGroup` (`ext_embodied_b_<slug>__*`, normalized to kernel length and collision limits), inheriting kernel `jsonschema` pre-validation ([0019](0019-semantic-capability-error-architecture.md)) and `BotPolicy` scoping, protected by a configurable disconnect grace window (`300s` default) returning `[temporarily_unavailable]` instead of thrashing Prompt KV-Caches on transient disconnects.

### Positive Consequences

- **Pure microkernel and cloud/edge deployment flexibility**: Zero changes to `crates/*`, `apps/server`, or `apps/cli`; operators can deploy `oms-ext-embodied` either beside `oms` or on an edge machine next to physical hardware.
- **Future-proof across games, simulators, and physical robots**: Any external language/repository can implement `om-body/0-alpha` without modifying O-Machine, and any remote Cerebellum API (NanoJev/DJev, fast LLMs, SmolVLA/π0.5/GR00T/GameDojo) plugs in via `om embodied cerebellum add`.
- **Strong safety and observability by construction**: Monotonic `directive_revision`, Latest-Wins backpressure, explicit `require_safety_unlock`, S1/S2 `CancelToken` preemption, untrusted telemetry tags, `BotStatus::Closed` / `TokenRevoked` teardown, and `SessionRecorder` trace inspection eliminate the most common real-time dual-brain failure modes.

### Negative Consequences

- Remote-only Cerebellum inference bounds closed-loop System-1 frequency to network + API latency (`1–20 Hz`), requiring Bodies themselves to own `20–1000 Hz` continuous interpolation, motor servo loops, and local disconnect watchdogs.
- Running a reverse WebSocket listener inside `oms-ext-embodied` requires operators to configure a reachable bind address (or TLS reverse proxy) when remote Bodies connect across machines, mitigated by `StdioTransport` for local adapters and configurable loopback defaults.
- Dynamic per-Body `CapabilityGroup` registration relies on the disconnect grace window (`300s` default) to avoid KV-cache churn during brief network blips; permanent offline cleanup only occurs after grace expiry or explicit Body removal.

## Pros and Cons of the Options

### Option 1: Standalone `extensions/embodied` with Remote `CerebellumRegistry`, Atomic `om-body/0-alpha` Protocol, Dynamic Per-Body `CapabilityGroup`s, and `Foreground`-Only Dialogue

- Good, because it preserves kernel purity, allows cloud or edge sidecar deployment, decouples Brain (`bot_model`), remote Cerebellums, and external third-party Bodies cleanly, keeps `jsonschema` + `BotPolicy` protection on Body domain tools, and enforces zero hardcoded domain priors.
- Bad, because real-time `20–1000 Hz` motor control must live in each Body Adapter rather than inside `oms-ext-embodied`, and network RTT caps System-1 decisions to `1–20 Hz`.

### Option 2: Add a 4th `EmbodiedPlane` inside `crates/kernel` and `apps/server`

- Good, because in-process coupling saves `< 1 ms` of loopback extension IPC.
- Bad, because it violates [0008](0008-extension-plane-and-hot-plug-architecture.md)'s pure microkernel boundary, introduces heavy binary media / WebSocket transport logic into `oms` for non-embodied users, prevents running the coordinator on a robot LAN edge node, and forces kernel releases whenever Body or Cerebellum protocols evolve.

### Option 3: Embed Local Inference Runtimes and Hardcode Domain Profiles

- Good, because local weights avoid network RTT when a dedicated GPU sits on the same host.
- Bad, because it pulls native CUDA/Metal/PyTorch/ONNX build dependencies into a pure-Rust personal agent extension, lags behind rapidly evolving VLA APIs, and bakes brittle assumptions (game postures, hardcoded `virtual_game` safety overrides, robot joint schemas) into a supposedly universal runtime.

### Option 4: Single Generic `body_tool(body_id, tool_name, args)` Pocket Tool

- Good, because the tool list never changes regardless of how many Bodies connect.
- Bad, because it bypasses kernel-compiled `jsonschema` validation ([0019](0019-semantic-capability-error-architecture.md)), prevents `BotPolicy` from granting or denying specific Body domain tools per Bot, and forces the Brain to guess tool parameter schemas from prose.

### Option 5: Request `timeline_submit` to Open a Parallel Chat Channel from Bodies

- Good, because in-game or room speech could directly drive `Foreground` without a separate channel adapter.
- Bad, because it fractures O-Machine's single-mind `Foreground` architecture, expands `om-ext-embodied`'s blast radius to full user-timeline injection, and conflates untrusted third-party ambient cues with authenticated owner speech.

## Links

- Governing spec: [0025 — Universal Real-Time Embodied Dual-Brain Extension (`extensions/embodied`)](../specs/0025-embodied-extension.md)
- Detailed design blueprint: [docs/research/embodied/design-draft.md](../research/embodied/design-draft.md)
- Related ADRs: [0004 — O-Machine v1.0 microkernel baseline](0004-microkernel-v1-baseline.md), [0007 — First-party MCP adapter (`rmcp 3.12`), single-track dynamic config, and `ControlNamespace` seam](0007-mcp-adapter-and-control-namespaces.md), [0008 — Unified `ExtensionPlane`, `5 Upcalls × 9 Syscalls` contract, and hot-pluggable out-of-process extensions](0008-extension-plane-and-hot-plug-architecture.md), [0011 — Unified `Signal` bus (`Observe` → `Signal`), tri-channel blast-radius isolation, and asynchronous inter-extension Pub/Sub](0011-unified-signal-bus-and-inter-extension-pubsub.md), [0012 — Declarative extension configuration (`[config]` / `[[config.fields]]`), isolated `ext.vault` storage, and `NeedsConfig` lifecycle](0012-declarative-extension-configuration-and-lifecycle.md), [0014 — Multimodal media compilation pipeline, 4-protocol tool-result parity, and cache-aware context media lifecycle](0014-multimodal-media-pipeline-and-context-lifecycle.md), [0016 — Standalone `extensions/browser` sidecar, `PinchTab` HTTP backend behind `BrowserBackend`, zero-plaintext credential injection, and deferred media plane](0016-browser-extension-architecture.md), [0017 — Symmetric least-privilege extension authorization across supervised, sidecar, token, and pairing paths](0017-symmetric-extension-authorization-and-external-sidecars.md), [0018 — Orthogonal `event.append` with Turn-boundary locking and first-class `Signal::TokenRevoked`](0018-passive-event-append-and-token-revocation-signals.md), [0019 — Unified semantic capability error architecture](0019-semantic-capability-error-architecture.md), [0020 — Standalone `extensions/scheduler` architecture](0020-scheduler-extension-architecture.md)
- External research & design references:
  - Physical Intelligence, *π0.5: A Vision-Language-Action Model with Open-World Generalization* (2025, high-level semantic subtask + low-level flow-matching action chunking): https://www.physicalintelligence.company/blog/pi05
  - Physical Intelligence, *Real-Time Execution of Action Chunking Flow Policies (RTC)* (`arXiv:2506.07339`, frozen-prefix asynchronous action-chunk inpainting under network/inference latency): https://arxiv.org/abs/2506.07339
  - NVIDIA Research, *GR00T N1: An Open Foundation Model for Generalist Humanoid Robots* (`arXiv:2503.14734`, dual-system VLM System 2 + diffusion action System 1): https://arxiv.org/abs/2503.14734
  - Hugging Face LeRobot, *SmolVLA & Asynchronous Inference Client-Server Protocol* (`arXiv:2506.01844`, decoupled remote policy server and local robot control): https://arxiv.org/abs/2506.01844
  - Figure AI, *Helix: A Vision-Language-Action Model for Generalist Humanoid Control* (2025, 7–9 Hz S2 semantic planner + 200 Hz S1 motor policy): https://www.figure.ai/news/helix
  - Google DeepMind, *Gemini Robotics 1.5* (2025, embodied reasoning + action model separation): https://deepmind.google/discover/blog/gemini-robotics-15-brings-ai-agents-into-the-physical-world/
  - AllenAI / NVIDIA, *NitroGen: An Open Foundation Model for Generalist Gaming Agents* (`arXiv:2512.23674`): https://arxiv.org/abs/2512.23674
  - Microsoft Research, *MANGO / GameDojo* & *DJev / NanoJev* single-forward parallel option evaluation architecture (`POST /api/evaluate`)
  - TypeSafe AI *SystemOne* (`POST https://api.typesafe.ai/v1/systemone`, `jev-latest`, `TypeSafe-Danger-Zone-Images` header) & OpenRouter *Decisions Alpha* (`POST https://openrouter.ai/api/alpha/decisions`): https://openrouter.ai/docs/overview/models
