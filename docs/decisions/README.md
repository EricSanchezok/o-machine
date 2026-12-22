# Decision log

Every durable choice with meaningful alternatives — architecture or process — lives in one place: this directory. Architecture and process decisions share the same format, lifecycle, and verifier. Specs own change contracts; commits own change history.

## Format

The format is **MADR (Markdown Any Decision Records)** with a documented `Class:` extension. Names and structure follow the industry standard so existing MADR tooling keeps working; the extension is ignored by tools that do not know it.

A decision record is a file named `NNNN-title.md` (4-digit zero-padded number, `-`, kebab-case title) directly inside this directory. Choose an unused number, normally max plus one, respecting known parallel reservations. The number is an immutable identity; gaps are allowed.

### Required sections

Every record contains exactly these `##` sections, in this order:

1. `## Status`
2. `## Context and Problem Statement`
3. `## Decision Drivers`
4. `## Considered Options`
5. `## Decision Outcome`
6. `## Pros and Cons of the Options`
7. `## Links`

`## Links` may be empty ("None.") but must exist. Additional `##` sections may follow `## Links` when a record needs them.

### Status line

The first non-empty line under `## Status` is the status value. Valid values:

- `Proposed` — the decision is being considered; not yet shipped.
- `Accepted` — the decision shipped; the record describes what is.
- `Rejected` — considered and declined; kept while its rationale prevents a tempting, meaningful mistake.
- `Deprecated` — no longer recommended; superseded by a linked record.
- `Superseded by [NNNN](NNNN-title.md)` — replaced by a newer record; the target must exist.

A record whose status is `Accepted`, `Deprecated`, or `Superseded by …` describes current or frozen reality. It is never rewritten into a different decision: to change a decision, add a new record and mark the old one `Superseded by NNNN`. Both records stay, cross-linked.

### Class line (extension)

The line immediately after the status value may be `Class: <value>`. It classifies the decision:

| Class | Covers |
|---|---|
| `architecture` | Structure of the shipped source: modules, boundaries, runtime vocabulary |
| `process` | Tooling, policy, workflow around the code: gates, package manager, conventions |
| `testing` | Test infrastructure and strategy |
| `feature` | A new user- or model-facing capability |
| `bug-fix` | Corrects a defect or closes a gap a postmortem surfaced |
| `simplification` | Removes code, behavior, or surface area without adding capability |

A missing `Class:` line is valid (it is an extension); an invalid value is a violation.

## Lifecycle

A decision starts `Proposed`. Once implemented, its status becomes `Accepted` and the record is kept current with what actually shipped (facts only — names, paths, structure — not the decision itself). A declined proposal is `Rejected`; delete a rejected record only when its rationale no longer prevents a plausible mistake. An obsolete accepted decision becomes `Superseded by NNNN` or `Deprecated`; never edit it into its opposite.

## Writing rules

- Create or update a record when a change chooses among meaningful alternatives and future maintainers may reasonably revisit the rationale. Do not create a decision record for routine implementation, mechanical refactors, obvious fixes already defined by regression tests, or work that merely follows an accepted decision; risk-boundary feature behavior belongs in a spec and change history belongs in commits.
- State the decision, what it beats, and what it gives up. `## Considered Options` lists genuine alternatives; `## Pros and Cons of the Options` records why the losers lost. A decision without its alternatives invites re-litigation.
- When a record relies on external evidence or an implementation source, cite it descriptively in `## Links` with a stable URL, DOI, or versioned permalink. Do not leave research or quantitative claims unlinked.
- Cross-reference records with relative Markdown links (`[0001](0001-title.md)`), never bare numbers.
- Document current reality, not change history. Put change stories in commits; the decision record states the live contract.

## Verifier

`scripts/verify-decisions.mjs` enforces: file naming, unique numeric identities, required sections, valid status values, valid `Class:` values when present, and `Superseded by NNNN` targets that exist. It exits non-zero on any violation. `scripts/run-gates.mjs` selects it from the manifest; an explicitly authorized managed hook calls the runner.

## Index

- [0000 — Use Markdown Architectural Decision Records](0000-use-markdown-architectural-decision-records.md)
- [0001 — repo-seed is a skill, not a template](0001-repo-seed-is-a-skill-not-a-template.md)
- [0002 — Self-governing repository design](0002-self-governing-repository-design.md)
- [0003 — repo-review instantiated per project](0003-repo-review-instantiated-per-project.md)
- [0004 — O-Machine v1.0 microkernel baseline](0004-microkernel-v1-baseline.md)
- [0005 — Unified `run_turn` runtime, three-timeline isolation, and stateful `Bot` architecture](0005-unified-runtime-and-bot-architecture.md)
- [0006 — SWMR SQLite (`rusqlite` + `tokio-rusqlite` + `deadpool-sqlite`) and sharded local FS CAS as default durable storage](0006-sqlite-swmr-and-fs-cas-storage.md)
- [0007 — First-party MCP adapter (`rmcp 3.12`), single-track dynamic config, and `ControlNamespace` seam](0007-mcp-adapter-and-control-namespaces.md)
- [0008 — Unified `ExtensionPlane`, `5 Upcalls × 9 Syscalls` contract, and hot-pluggable out-of-process extensions](0008-extension-plane-and-hot-plug-architecture.md)
- [0009 — Standalone `extensions/workspace` execution extension, Cloud Linux Sidecar first, and non-blocking limits](0009-workspace-extension-architecture.md)
- [0010 — Per-device channel isolation, dedicated read-only `WS /v1/observe`, and host `OracleHost` overlays](0010-remote-oracle-readonly-observe-and-channel-isolation.md)
- [0011 — Unified `Signal` bus (`Observe` → `Signal`), tri-channel blast-radius isolation, and asynchronous inter-extension Pub/Sub](0011-unified-signal-bus-and-inter-extension-pubsub.md)
- [0012 — Declarative extension configuration (`[config]` / `[[config.fields]]`), isolated `ext.vault` storage, and `NeedsConfig` lifecycle](0012-declarative-extension-configuration-and-lifecycle.md)
- [0013 — Inference error taxonomy (`RecoveryClass`), unified Oracle retry+failover scheduling, and decoupled kernel recovery](0013-inference-error-taxonomy-and-recovery-architecture.md)
- [0014 — Multimodal media compilation pipeline, 4-protocol tool-result parity, and cache-aware context media lifecycle](0014-multimodal-media-pipeline-and-context-lifecycle.md)
- [0015 — Tape-native, sleep-time consolidated, dual-tier `extensions/memory` architecture](0015-memory-extension-architecture.md)
- [0016 — Standalone `extensions/browser` sidecar, `PinchTab` HTTP backend behind `BrowserBackend`, zero-plaintext credential injection, and deferred media plane](0016-browser-extension-architecture.md)
- [0017 — Symmetric least-privilege extension authorization across supervised, sidecar, token, and pairing paths](0017-symmetric-extension-authorization-and-external-sidecars.md)
- [0018 — Orthogonal `event.append` with Turn-boundary locking and first-class `Signal::TokenRevoked`](0018-passive-event-append-and-token-revocation-signals.md)
- [0019 — Unified semantic capability error architecture](0019-semantic-capability-error-architecture.md)
- [0020 — Standalone `extensions/scheduler` architecture: event-driven SQLite engine, exposure-split tools, default-ON proactive Heartbeat, and full-client Control API](0020-scheduler-extension-architecture.md)
- [0021 — Pure-kernel primitives: `Bot.labels`, kernel-owned single-track `ext.*` with `ExtensionSupervisor`, exhaustive `ReasoningEffort` & `route_aliases`, and normalized `Event.idempotency_key`](0021-core-primitives-labels-ext-directory-and-reasoning.md)
- [0022 — Link-time capability symbol resolution and surface-driven system prompt assembly](0022-dynamic-capability-linking-and-surface-driven-prompts.md)
- [0023 — Agent-Native tool surface, per-entry exposure narrowing, and hybrid output projections](0023-agent-native-tool-surface-and-output-projections.md)
- [0024 — Standalone `extensions/realtime` control broker over official pure-Rust `livekit-api`, dual-sync Floor Control, and zero-media microkernel boundary](0024-realtime-extension-architecture.md)
- [0025 — Standalone `extensions/embodied` architecture: remote API-first Cerebellum registry, domain-agnostic Body Protocol (`om-body/0-alpha`), dynamic per-Body capability groups, and zero-prior dual-brain coordination](0025-embodied-extension-architecture.md)
- [0026 — Client-Ready Core Surface: stateless KERI-signed blob tickets, unified core `control.list` reflection, and exposing existing kernel primitives without microkernel bloat](0026-client-ready-core-surface-and-stateless-blob-tickets.md)
- [0027 — Standalone `extensions/todo` architecture: zero-syscall single-Bot todo list, `set` + `update` surface, per-step notes/refs, and honest `Paused` turn-end semantics](0027-todo-extension-architecture.md)
- [0028 — Extension Ecosystem Foundation: `om-ext/1` ABI window, versioned contracts, DAG supervision, two-layer identity, Ed25519 trust ring, and 4-in-1 atomic rollback](0028-extension-ecosystem-foundation.md)
- [0029 — Multi-contributor release automation, channel isolation, zero-recompile containers, and SLSA supply-chain provenance](0029-multi-contributor-release-and-supply-chain-pipeline.md)
- [0030 — Concurrent Foreground Trajectory Execution: Algebraic `CapabilityEffect`, Single-Track Commutativity Config, and Versioned Commit Ledger](0030-concurrent-foreground-trajectory-execution.md)
- [0031 — Single-Source 4-Slot Model Routing (`ModelSlot`), Independent Per-Slot `ReasoningEffort`, and Compile-Time-Safe `InferenceTarget`](0031-four-slot-model-routing-and-explicit-inference-target.md)
- [0032 — Flat Agent-Native Message Tool Arguments (`text` + `blobs`) with Kernel-Authoritative `BlobStore::head` Resolution](0032-flat-agent-native-message-tool-arguments.md)
- [0033 — Flat Single-Entry Agent-Native Scheduler Tool Surface and Ops-Knob Convergence](0033-flat-agent-native-scheduler-tool-surface.md)
- [0034 — Bind execution to the Body control revision](0034-body-control-revisions.md)
- [0035 — Bind discrete choices to the effective assignment](0035-contextual-discrete-control.md)
- [0036 — Match skill prerequisites against mounted operations](0036-conditional-skills.md)
- [0037 — First-class multi-vendor decision protocols, multi-client Cerebellum discovery, and operator-owned routing](0037-first-class-decision-protocols-and-operator-owned-cerebellum.md)
- [0038 — Embodied whisper channel framing and single-watermark pre-commit dialogue guard](0038-embodied-whisper-isolation-and-dialogue-watermark-guard.md)
- [0039 — Agent-Native Embodied Surface and Static Body Context Projection](0039-agent-native-embodied-surface-and-static-body-context.md)
- [0040 — First-Party Desktop Companion (`apps/homie`): self-contained nested workspace, two-window Tauri v2 host, deterministic `ts-rs` bridge, and anti-drift UI guardrails](0040-homie-desktop-companion-architecture.md)
- [0041 — External AI Coding-Agent Skills Distribution, CLI Self-Update, and Drift Detection](0041-external-agent-skills-and-cli-self-update.md)
- [0042 — Embodied Turn-Scoped S1/S2 Yield, Emergency Release Parity, Non-Actuating Domain Tools, and Single-Option Short-Circuit](0042-embodied-turn-scoped-yield-release-and-single-option-short-circuit.md)
- [0043 — Body-Declared Static Cerebellum Guidance and Bounded `ControlAck` Halt Barrier](0043-body-declared-cerebellum-guidance-and-control-ack-barrier.md)
- [0044 — Domain-Agnostic Steady-State Decision Continuation](0044-embodied-steady-state-decision-continuation.md)
- [0045 — Host-Managed Self-Administration Extension (`extensions/ops`)](0045-host-managed-self-ops-extension.md)
- [0046 — CLI-First Capability Bridge (`om-call`), Group Prerequisites & Standalone-CLI Boundary](0046-cli-first-capability-bridge-and-group-prerequisites.md)
- [0047 — Sideband Brain Activity Telemetry (`body.activity`) for Embodied Bodies](0047-embodied-sideband-brain-activity-telemetry.md)
- [0048 — Single-Option Quiet Continuation and Event-Driven Cruise Throttling in `oms-ext-embodied`](0048-embodied-single-option-quiet-and-cruise-continuation.md)
- [0049 — Agent-Native Kernel Bot Orchestration Surface, Incremental `patch_bot`, Same-Lock Batch FIFO Ordering, and Typed `MountedScope`](0049-agent-native-bot-orchestration-surface.md)
- [0050 — Cooperative `InterruptPolicy::Detach` and Unified Four-Tier Priority Ladder](0050-cooperative-capability-detach-and-priority-ladder.md)
- [0051 — Lossless MCP JSON Schema Normalization and Provider-Layer Wire Adaptation](0051-lossless-mcp-schemas-and-provider-layer-adaptation.md)
- [0052 — Let a Body request a timely handoff after a physical tool settles](0052-embodied-directive-resumption.md)
- [0053 — Synchronize a Body when control changes](0053-embodied-lease-retries.md)
- [0054 — Identify each admitted notification across extension restarts](0054-embodied-notification-identity.md)
- [0055 — Iroh 1.x QUIC NAT-Traversal Transport Layer (`iroh://`)](0055-iroh-quic-transport-layer.md)
- [0056 — Limit control failover to connection setup](0056-control-request-replay.md)
- [0057 — Project pairing routes from a single device grant](0057-pairing-address-ownership.md)
- [0058 — Conversation views and media lifetime in Roamie](0058-roamie-conversation-and-media.md)
- [0059 — Focused Bot execution in Roamie](0059-roamie-bot-threads.md)
- [0060 — Request capacity and upload ownership in Roamie](0060-roamie-runtime-capacity.md)
- [0061 — Server time for Roamie media links](0061-roamie-server-time.md)
- [0062 — Native handles and typed bindings for Roamie](0062-roamie-native-bindings.md)
- [0063 — Native cancellation and resource lifetime in Roamie](0063-roamie-native-lifetimes.md)
- [0064 — One mobile session across chat, work and speech](0064-roamie-mobile-host.md)
- [0065 — Shared speech configuration and local interruption](0065-shared-speech.md)
- [0066 — Separate notification intent from provider delivery](0066-mobile-notifications.md)
- [0067 — Share speech onset, buffering and endpointing across mobile platforms](0067-roamie-capture.md)
- [0068 — Device-local progress with an expiring conversation link](0068-roamie-progress.md)
- [0069 — Remember loss of access across mobile restarts](0069-roamie-pairing-access.md)
- [0070 — Present chat by message and expose work on demand](0070-roamie-conversation-interactions.md)
- [0071 — Read a Bot conversation from the Bot's perspective](0071-roamie-bot-conversations.md)
- [0072 — Keep confirmed Bot delivery independent of the visible timeline](0072-roamie-confirmed-bot-delivery.md)
- [0073 — Independent mobile contracts and pure state transitions for Roamie](0073-roamie-domain-boundary.md)
- [0074 — Evidence for hands-free replies on a shared channel](0074-roamie-reply-attribution.md)
- [0075 — Local durability and credential ownership in Roamie](0075-roamie-local-storage.md)
- [0076 — Use the Homie capybara for Roamie and Luce for conversation](0076-roamie-brand.md)
- [0077 — Independent lifetime for downloaded Roamie media](0077-roamie-disposable-media.md)
- [0078 — Session ownership and durable synchronization in Roamie](0078-roamie-session-runtime.md)
- [0079 — Recovery ownership in Roamie](0079-roamie-recovery-ownership.md)
