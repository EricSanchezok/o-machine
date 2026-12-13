# 0037 — First-Class Multi-Vendor Decision Protocols, Multi-Client Cerebellum Discovery, and Operator-Owned Routing

## Status

Accepted
Class: architecture

## Context and Problem Statement

In [0025](0025-embodied-extension-architecture.md), `extensions/embodied` introduced a remote API-first `CerebellumRegistry` with four `CerebellumProtocol` variants (`djev_evaluate`, `open_ai_chat`, `action_chunk`, `http_custom`). As the parallel decision-model ecosystem matured across multiple independent providers — OpenRouter Decisions Alpha (a multi-model gateway hosting 48+ decision models with unified multimodal `state` and live `/api/v1/models?output_modalities=decisions` catalog), TypeSafe AI SystemOne (`/v1/systemone`), Google Gemini Decisions (`/v1beta/decisions` with `x-goog-api-key` and raw-base64 `image` parts), OpenAI Decisions (`/v1/decisions` with array `questions`/`answers` and `input_text`/`input_image`), and self-hosted `DJev-serve`/`NanoJev` (`/api/evaluate`) — three structural defects surfaced:

1. **Stringly-typed dialect sprawl inside `djev_evaluate`**: Stuffing multiple incompatible vendor wire schemas and auth conventions behind `extra.dialect` + URL heuristics (`djev.rs` monolith) broke clean schema typing, prevented clients from rendering protocol-specific forms with canonical defaults, and left Gemini Decisions and OpenAI Decisions unsupported.
2. **Incomplete multi-client onboarding primitives**: Unlike `OracleHost` (`oracle.*` in `apps/server`), `embodied` lacked built-in protocol catalog discovery (`<ns>.cerebellum.catalog`), live remote model discovery (`<ns>.cerebellum.discover_models`), unsaved draft connectivity testing (`<ns>.cerebellum.test` with `draft` + `reuse_secret_from_id`), optional default endpoints on `upsert`, `protocol`/`clear_default_for_mode` on `patch`, and zero-downtime live hot-rebind when an operator switches a Body's Cerebellum while a Bot is attached.
3. **Asymmetric Bot cognitive burden**: O-Machine's Foreground does not pick or inspect `bot_model` IDs when spawning a specialist Bot — model selection is strictly operator-owned via Control Plane slots ([0031](0031-four-slot-model-routing-and-explicit-inference-target.md)). Yet `embodied` exposed `attach.cerebellum_id`, `set_directive.cerebellum_override`, and raw `active_cerebellum_id` strings to the Bot even though the Bot has no tool to list, probe, or understand registered Cerebellums, creating hallucination risk and redundant prompt schema tokens.

## Decision Drivers

- **First-class symmetry with `crates/proto::WireProtocol` and `OracleHost`**: Every distinct wire protocol family is a first-class enum variant with single-source metadata (`ALL`, `as_str`, `default_endpoint`, `default_model`, `default_auth_header`, `requires_model`, `supports_live_model_discovery`), and multi-client UIs (CLI, Web, Desktop, Mobile) consume the same self-describing `<ns>.cerebellum.*` Control Plane RPCs without duplicating provider tables.
- **Zero driver duplication via `DecisionWire` separation**: Share prompt framing, stable tag-family hierarchical grouping, chain-rule joint probability/entropy calculation, axis/escalation parsing, and cancellable probing in one generic `DecisionDriver<W: DecisionWire>` while isolating each vendor's wire encoding/decoding into a dedicated ~100-line codec module.
- **Zero-cognitive-load Bot surface**: Follow `agent-native-surface` and core's operator-owned model routing ([0031](0031-four-slot-model-routing-and-explicit-inference-target.md)) — Bots control *what* a Body does (`attach`, `set_directive`, `stop`, `observe`, domain tools), while operators own *which* Cerebellum model drives System-1 via Control Plane RPCs with live hot-rebind.
- **Single-track pre-1.0 cleanliness**: Replace `djev_evaluate`, `extra.dialect`, `attach.cerebellum_id`, and `set_directive.cerebellum_override` cleanly without legacy shims or dual-track fallbacks.

## Considered Options

1. **Promote all five decision wire formats to first-class `CerebellumProtocol` variants backed by `DecisionDriver<W: DecisionWire>`, add multi-client Control Plane discovery & draft-probing RPCs with live hot-rebind, and make Cerebellum routing strictly operator-owned** (Chosen)
2. **Keep `djev_evaluate` and add more `extra.dialect` string values (`gemini_decisions`, `openai_decisions`) while leaving Bot `cerebellum_id`/`cerebellum_override` arguments intact**
3. **Sink decision-model routing into core `crates/oracle` / `OracleHost` alongside chat LLMs**

## Decision Outcome

Chosen option: **Option 1** — evolve `extensions/embodied` along a single clean mainline with three coordinated layers:

1. **Eight First-Class `CerebellumProtocol` Variants & Modular `driver/decision/`**:
   - Replace `DjevEvaluate` + `extra.dialect` with five parallel decision variants (`openrouter_decisions`, `typesafe_systemone`, `gemini_decisions`, `open_ai_decisions`, `decision_evaluate`) alongside `open_ai_chat`, `action_chunk`, and `http_custom`.
   - Split the monolithic `driver/djev.rs` into `cerebellum/driver/decision/{mod,openrouter,typesafe,gemini,openai,evaluate}.rs` sharing `DecisionDriver<W: DecisionWire>`, and rename `openai.rs` → `openai_chat.rs` and `custom.rs` → `http_custom.rs`.
   - Require explicit `model` on multi-model protocols (`openrouter_decisions`, `open_ai_chat`) while supplying canonical defaults on single-model direct protocols (`jev-latest`, `gemini-decision-1`, `gpt-6-luna`, `local-decision`); default `endpoint` from `protocol.default_endpoint()` when omitted; honor `spec.auth_header_name -> spec.protocol.default_auth_header() -> Authorization: Bearer` (`x-goog-api-key` for `gemini_decisions`).
2. **Multi-Client Control Plane Parity (26 RPCs) & Zero-Downtime Live Hot-Rebind**:
   - Add `<ns>.cerebellum.catalog` (single-source protocol descriptors + curated models) and `<ns>.cerebellum.discover_models` (live OpenRouter `GET /api/v1/models?output_modalities=decisions` with 5-minute TTL cache, `query`/`vision_only`/`free_only`/`refresh` filters, and `Actor::Control` enforcement on custom `endpoint` overrides to prevent extension SSRF).
   - Upgrade `<ns>.cerebellum.test` to accept either `{ "id": "..." }` (saved entry, resetting open circuit breaker on pass) or `{ "draft": { ... } }` (ephemeral probe with inline `api_key` or `reuse_secret_from_id`, persisting nothing).
   - Add `protocol` and `clear_default_for_mode` to `<ns>.cerebellum.patch`, optional `endpoint` to `<ns>.cerebellum.upsert`, and `SessionCoordinator::on_cerebellum_binding_changed` / `on_all_cerebellum_bindings_changed` so operator binding or Cerebellum updates hot-swap live sessions without dropping Bot leases (resetting stateful remote sessions and pausing cleanly on switch to Brain-only).
   - Mirror all new operations in `EmbodiedControlHandle`, `EmbodiedControlClient`, and `om embodied cerebellum {catalog, models, add, patch, test}`.
3. **Operator-Owned Routing & Zero-Cognitive-Load Bot Surface**:
   - Remove `attach.cerebellum_id`, `set_directive.cerebellum_override`, `Directive.cerebellum_override`, and `BodySession.session_cerebellum_override`.
   - Collapse `CerebellumRegistry::resolve_for_session` to a 3-step operator-authoritative chain: `body.cerebellum_disabled -> body.default_cerebellum_id -> mode_defaults -> fallback_id`.
   - Replace `active_cerebellum_id` in Bot `list_bodies` / `attach` receipts with `autonomous_control: bool`, while retaining full `active_cerebellum_id` on operator Control Plane `SessionSnapshot`.

### Positive Consequences

- Clients (CLI, Web, Desktop, Mobile) can render dynamic provider pickers, live OpenRouter model search, and pre-save "Test Connection" buttons purely from `<ns>.cerebellum.{catalog, discover_models, test}` with zero hardcoded provider tables.
- Adding a future decision protocol requires implementing one small `DecisionWire` codec (~80–120 lines) without duplicating prompt framing, hierarchical option grouping, or probability math.
- Bots focus solely on intent, observation, and domain tools with smaller schemas, zero phantom `cerebellum_id` hallucinations, and instant operator hot-swapping across providers or into Brain-only mode.

### Negative Consequences

- Breaking pre-1.0 contract change for callers still passing `protocol = "djev_evaluate"`, `extra.dialect`, `attach.cerebellum_id`, or `set_directive.cerebellum_override`; all in-repo callers, CLI flags, tests, docs, and companion deployment scripts are updated atomically in the same change.
- Bots cannot request ad-hoc per-directive Cerebellum model swaps on their own; operators switch Cerebellums live via Control Plane (`om embodied body bind`) or declarative Body configuration.

## Pros and Cons of the Options

### Option 1: First-Class Protocols + `DecisionDriver<W>` + Multi-Client Discovery/Draft Probe + Operator-Owned Routing

- Good, because wire protocols are strictly typed, `DecisionWire` isolates vendor differences cleanly, multi-client UIs get full `OracleHost`-grade onboarding primitives, live hot-rebind avoids Bot disconnects, and Bot prompts stay minimal and free of unobservable IDs.
- Bad, because it is a breaking pre-1.0 contract update across `om-ext-embodied` and companion docs/provisioning scripts.

### Option 2: Extend `djev_evaluate` with More `extra.dialect` Values and Keep Bot Overrides

- Good, because existing `djev_evaluate` JSON payloads keep working unchanged.
- Bad, because `extra.dialect` hides incompatible auth headers (`x-goog-api-key`), request schemas (array vs map `questions`, `input` vs `state` multimodal shapes), and model requirements inside untyped maps, while keeping dead cognitive weight on the Bot tool surface.

### Option 3: Sink Decision Models into Core `crates/oracle` / `OracleHost`

- Good, because API keys and models would live in one server-wide registry.
- Bad, because parallel discrete option-probability evaluation (`questions`/`criteria`/`probabilities`, `ActionChunk`, `OMBF` vision streams) is fundamentally embodied System-1 actuation rather than general System-2 chat inference, and sinking it into core would violate [0004](0004-microkernel-v1-baseline.md), [0008](0008-extension-plane-and-hot-plug-architecture.md), and [0025](0025-embodied-extension-architecture.md).

## Links

- Amends protocol and routing details of: [0025 — Standalone `extensions/embodied` architecture](0025-embodied-extension-architecture.md)
- Governing spec: [0025 — Universal Real-Time Embodied Dual-Brain Extension (`extensions/embodied`)](../specs/0025-embodied-extension.md)
- Symmetry references: [0031 — Single-Source 4-Slot Model Routing (`ModelSlot`)](0031-four-slot-model-routing-and-explicit-inference-target.md), [0023 — Agent-Native tool surface and output projections](0023-agent-native-tool-surface-and-output-projections.md)
- External vendor protocol references:
  - OpenRouter Decisions API & live model catalog (`GET https://openrouter.ai/api/v1/models?output_modalities=decisions`, `POST https://openrouter.ai/api/alpha/decisions`): https://openrouter.ai/docs/overview/models
  - TypeSafe AI SystemOne (`POST https://api.typesafe.ai/v1/systemone`, `jev-latest`, `TypeSafe-Danger-Zone-Images`): https://api.typesafe.ai
  - Google Gemini API (`x-goog-api-key`, `POST https://generativelanguage.googleapis.com/v1beta/decisions`): https://ai.google.dev/api
  - OpenAI API (`Authorization: Bearer`, `POST https://api.openai.com/v1/decisions`): https://platform.openai.com/docs/api-reference
