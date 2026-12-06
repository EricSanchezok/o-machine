---
name: repo-review
description: Use when reviewing a pull request or a change in this repository — orients the reviewer to this repository's standards (AGENTS.md conventions, decision log, gates) and the review-specific checks that code alone cannot show
---

# Reviewing a change in this repository

Read the diff, the owning docs, the decision log, and enough surrounding code to understand the design before judging it. **Blocking requirements** are hard: a violation blocks the change. **Manual checks** rank remaining risk by this project's real failure modes — apply the ones the change touches, not every one, to every change.

## Sources of truth

- [AGENTS.md](../../../AGENTS.md): standing repository rules.
- [docs/AGENTS.md](../../../docs/AGENTS.md): documentation placement and prose discipline.
- [docs/decisions/](../../../docs/decisions/): durable design rationale. Disagreement with a decision record is a design discussion, not an automatic veto.
- [docs/specs/](../../../docs/specs/): risk-triggered change contracts.
- [docs/testing.md](../../../docs/testing.md): risk-to-layer selection, test topology, evidence rules, and maintenance budget.
- [docs/architecture.md](../../../docs/architecture.md): the module map and seams.

## Blocking requirements

### Universal (applies to any repository)

1. **New prose receives semantic review.** Critically review every added or changed Markdown passage, JSDoc, comment, prompt, description, diagnostic, and visible string. Verify required coverage, accuracy, placement, and editorial quality against the owning code or behavior; automated checks do not establish those properties.
2. **Docs match the code.** Config, defaults, errors, wire fields, events, and public behavior update the owning docs and JSDoc in the same diff.
3. **Contracts and decisions use the right artifact.** A risk-boundary change has an Approved spec; a durable choice with real alternatives has a decision record. Do not demand an ADR as a change log.
4. **Tests provide minimum sufficient behavior evidence.** Name the meaningful regression each changed test prevents and place its primary evidence at the lowest sufficiently real boundary. A fix links an existing deterministic reproduction or adds a regression test that fails before the fix and passes afterward; redundant coverage or implementation-only assertions do not satisfy this requirement.
5. **External-source provenance is retained.** If implementation is materially derived from a paper, article, community post, benchmark, research report, or copied/adapted code, cite it at the closest stable code location or link that location to a decision record whose `## Links` cites the source. A pull request, issue, prompt, or chat-only citation does not count; copied or adapted material also preserves applicable license and NOTICE requirements.

### Project-specific (instantiated at seed time from this project's own rules)

1. **Strict module DAG acyclicity & zero-`kernel`/zero-`oracle` client purity:** Preserve the one-way dependency graph in [docs/architecture.md](../../../docs/architecture.md) (`proto` <- `store` & `telemetry` & `oracle` <- `hook` & `observe` & `skill` <- `capability` <- `runtime` <- `bot` <- `gateway` <- `foreground` <- `kernel`); `proto` must never depend on `kernel` or async runtime traits, and `gateway[client]`, `sdk`, `apps/cli`, and `extensions/*` must never depend on `kernel` or `oracle`.
2. **Three-timeline isolation, per-device channels & owner-scoped pin-before-append blob safety:** Each paired client surface owns an independent `Timeline::Channel(source_id)` stream with no cross-device chat mirroring ([ADR 0010](../../../docs/decisions/0010-remote-oracle-readonly-observe-and-channel-isolation.md)). Permanent `Timeline::Foreground`/`Timeline::Channel` events (`pin("kernel:events", ...)`), durable skills (`pin("kernel:skill:<name>", ...)`), and remote skills (`pin("kernel:remote_skill:<source_id>:<epoch>", ...)`) must pin before persisting metadata, while `Timeline::Bot` intermediate blobs remain unpinned for TTL cleanup and `DataClientFrame::Sync` reads strictly from `Timeline::Channel`.
3. **Total-order resource locking, disconnect cleanup & plane/secret least privilege:** `CapabilityRegistry` must sort `(scope, key)` `Resource` leases in deterministic lexicographical order before atomic acquisition, enforce Stage-1 `CapabilityExposure` (`Foreground | Bot | Both`) and `BotPolicy` isolation, and release held leases / fail in-flight calls (except `InterruptPolicy::Detach`) immediately upon Extension Plane (`WS /v1/extension`) disconnect. Control Plane `WS /v1/observe` must remain strictly non-exclusive and read-only (`planes.control && extension.is_none()`, terminating with `Close(1008)` on token revocation). Host `OracleHost` must persist secrets strictly inside AEAD `oracle.vault` (`is_valid_secret_namespace`, unreachable via generic `secret.*` RPCs) and never mutate `config.toml` or `secrets.env`.
4. **Deterministic failover and cancellation accounting:** `Oracle::infer` may fail over across models only before emitting the first `InferDelta`, and must still return `InferOutcome { finish_reason: FinishReason::Cancelled, usage, .. }` when cancelled via `CancelToken` so partial `Usage` is recorded; `OracleRouter::probe_model_with_cancel` must return `KernelError::Cancelled` whenever `cancel.is_cancelled()` or `FinishReason::Cancelled`.
5. **Single-track pre-1.0 evolution:** Reject backward-compatibility shims, deprecated aliases, dual-track code paths, or dead legacy fallback branches; contract changes must update all in-repository callers directly in the same diff.
6. **Ubiquitous language, abbreviation boundary, single-source helpers, and upstream-downstream sync:** Public module paths, types, constants, traits, struct fields, and method signatures must align 1:1 with [docs/architecture.md](../../../docs/architecture.md), `docs/specs/`, and [docs/development.md](../../../docs/development.md#naming-and-contract-alignment). Enforce the abbreviation-vs-full-word boundary (100% `OMACHINE_*` for every O-Machine env var with zero `OM_*` drift; short forms only for binaries/compact prefixes/model tool names; full domain words for Rust public APIs and constants such as `CONTROL_*`). Reject new synonyms, mixed half-abbreviations within the same layer, copy-pasted validation/metadata helpers across `apps/cli` and `extensions/*` (hoist shared pure contracts into `crates/proto`), leaked internal scaffolding (`*Deps`, internal guards/loops marked `pub` instead of `pub(crate)`), or upstream renames/signature changes that leave downstream callers, tests, or docs out of sync.
7. **Dedicated modular `tests/{unit,integration}/` suites (no inline `src/` tests, no monoliths):** Follow [docs/testing.md](../../../docs/testing.md#test-topology): reject any inline `#[cfg(test)]` modules or test-only helpers inside `src/` (every crate sets `[lib] test = false`), and split all tests by domain under `crates/<crate>/tests/unit/` and `crates/<crate>/tests/integration/` (with shared doubles under `tests/integration/harness/`) rather than accumulating monolithic test files.
8. **Single environment, path-layout, and logging boundaries:** Core library crates (`crates/*`) must stay free of implicit `std::env::var*` reads and tracing subscribers. Every executable (`apps/*` and `extensions/*`) must centralize all `OMACHINE_*` env var names, `ENV_SPECS` metadata, and `std::env` lookups inside its single `src/env.rs` (enforced deterministically by `scripts/verify-rust-hygiene.mjs`), derive host directories and config paths exclusively through `ServerLayout` / `ClientLayout` (no ad-hoc `.join("config.toml")` or duplicated default literals), and own subscriber/rolling-file setup solely in `src/logging.rs` or `sdk::daemon`.

## Manual checks

### Project-specific (instantiated at seed time from this project's stack and known failure modes)

- **Unified `PriorityInbox` & `run_turn` preemption scopes:** Verify `Priority::Urgent` cancels only `step_cancel` (`PreemptStep`), commits paired/partial step facts, drains `Urgent` messages, and continues the turn, whereas `High / Normal / Low` queue until step boundary and `DataClientFrame::Cancel` / `stop` / `close` / `shutdown` cancel `turn_abort` (`AbortTurn`).
- **100% explicit `send` & `talk` without auto-echo loops:** Confirm human replies flow exclusively via `send(target, parts)` (with `RESERVED_RELIABLE_SLOTS` protecting reliable frames from `StreamFrame` bursts) and agent-to-agent messages flow via `talk` as `EventKind::User` without auto-forwarding `final_response`.
- **KV-cache-preserving 4-zone contexts & compaction:** Confirm `ctx.system` (`Zone 0`) stays static across turns, `Zone 1` sits at `ctx.items` head, and `Bot` compaction deterministically re-inserts `BotRecord.anchor` whenever `anchor.event_id <= compacted_through_id`.
- **Zero-copy inference & offload bounds:** Verify `InferRequest<'_>` and `InferDelta<'_>` borrow `Context` and SSE buffers without `O(N²)` cloning, and check that oversized `CapabilityResult` outputs offload to `BlobStore` before persistence.

### Universal fallbacks (apply where the project has no specific rule)

- **Intent and interface contracts:** trace both sides of every changed interface. Confirm the implementation matches the change and any decision record, including errors, cancellation, ownership, and disposal.
- **Lifecycle and concurrency:** for async setup, callbacks, processes, or teardown, check races before publication, cancellation during awaits, independent error reporting, and complete cleanup.
- **Human readability:** read changed code from its entry point downward. The primary path stays understandable without opening every helper. Challenge abstractions that only forward or rename, mixed abstraction levels, misleading or generic names, new synonyms for existing concepts, and logic outside its owning boundary. Block when these make behavior unreliable to infer, hide effects or cost, or violate established vocabulary or boundaries; otherwise report subjective polish as advisory. Line counts, parameter counts, duplication, and complexity scores are signals, not verdicts.
- **Scope and necessity:** map each abstraction, option, defensive copy, and compatibility path to its current contract and consumer. Challenge unrelated features and speculative generality.
- **Bounds cover the final operation:** probe tiny and exact limits, oversized chunks, and multibyte text for byte limits.
- **Test value and boundary:** identify the contract each changed test owns, challenge duplicate evidence, and use the real shipped entry path whenever packaging, configuration, process setup, or wiring is part of the risk.
