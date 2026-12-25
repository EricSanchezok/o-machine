# 0015 — Tape-Native, Sleep-Time Consolidated, Dual-Tier `extensions/memory` Architecture

## Status

Accepted
Class: architecture

## Context and Problem Statement

O-Machine operates as a continuous personal AI agent built around a singleton lifelong `Foreground` consciousness spanning independent per-device channels (`Timeline::Channel`), persistent stateful specialist `Bot`s (`Timeline::Bot`), an immutable append-only `EventStore`, a KV-cache-aligned 4-zone context (`Zone 0` static prefix with `AgentExposure`-scoped `StaticSlot`s capped at `16 KiB` / `16` slots per extension within a `96 KiB` default global ceiling, `Zone 1` rolling compaction summary, `Zone 2` active timeline history, and `Zone 3A` ephemeral `BeforeInfer` tail), pure-data semantic-free `BotPolicy` filtering, manifest-declared hot-reloaded extension configuration (`[config]` / `[[config.fields]]` + `LiveExtensionConfig`), and a unified `5 Upcalls × 9 Syscalls` `ExtensionPlane` with `SignalBus` and inter-extension Control RPC ([0005](0005-unified-runtime-and-bot-architecture.md), [0008](0008-extension-plane-and-hot-plug-architecture.md), [0011](0011-unified-signal-bus-and-inter-extension-pubsub.md), [0012](0012-declarative-extension-configuration-and-lifecycle.md)).

Long-horizon personal memory in this topology exposes failure modes that naive vector RAG (`memory_search` / `memory_get` over flat chunks) and ephemeral coding-session conventions (`CLAUDE.md` / pre-compaction flush) cannot solve:

1. **Temporal blindness and knowledge contradictions**: Pure cosine similarity cannot distinguish superseded user preferences or project decisions from current truth, causing stale and current facts to conflict in context.
2. **Multi-tier isolation, future peer-receptionist Bots, and context poisoning**: Deep technical findings originate inside internal `Timeline::Bot` trajectories, while future multi-machine extensions will spawn per-peer receptionist `Bot`s with distinct trust tiers (e.g., public stranger, colleague, family) governed by `BotPolicy`. Hardcoding fixed single-user scope enums breaks future trust tiers, whereas default-open memory access risks leaking private memory or letting untrusted external inputs poison personal memory.
3. **KV-cache economics vs automatic recall**: Mutating `Zone 0` static prompt slots on every turn invalidates provider prompt caches across Anthropic, OpenAI, and Gemini, whereas naive per-turn RAG injection without calibrated abstention induces hallucinations on unanswerable queries.
4. **Single-host lightweight ergonomics vs external memory stacks**: Full-featured external open-source engines (Vectorize Hindsight requiring Python + 4–8 GB RAM + PostgreSQL/pgvector, Zep Graphiti requiring Python + Neo4j/FalkorDB, EverMemOS requiring MongoDB + Elasticsearch + Milvus + Redis, or AGPL-3.0 services such as OpenViking and Honcho) conflict with O-Machine's lightweight single-binary `om ext install`, MPL-2.0 licensing, `oms backup` cohesion, and unified `OracleHost` model routing and billing.
5. **Out-of-the-box bilingual semantic recall**: Pure lexical BM25 misses paraphrased semantic associations, yet requiring users to configure separate external embedding API keys breaks out-of-the-box usability.

## Decision Drivers

- **Zero kernel bloat and zero external infrastructure**: Implement memory strictly as a first-party hot-pluggable out-of-process extension (`extensions/memory`, package `om-ext-memory`) on top of `crates/sdk` using the workspace's bundled SQLite inside the extension's isolated `0700` data directory, keeping `oms` minimal and `oms backup` self-contained.
- **Faithful alignment with proven, semantic-free frontier primitives**: Adopt Vectorize Hindsight's 3-tier epistemic model (`world` / `experience` / `observation` + `Mental Models`), TEMPR 4-way parallel retrieval + spreading activation + RRF + cross-encoder reranking, 4 graph edge families, and arbitrary `bank` + `tags` partitioning; combine with Zep/Graphiti's bi-temporal invalidation (`valid_from_ms` / `valid_to_ms` / `superseded_by`), `Event::created_at` anchoring, and reasoning-first conflict resolution; and pair with Letta/AutoDream sleep-time consolidation and Mastra KV-cache prefix stability—avoiding ad-hoc hardcoded domain enums.
- **Semantic-free isolation aligned with `BotPolicy` and future multi-machine peers**: Isolate memory strictly via arbitrary hierarchical `bank` paths and per-Bot `bot_bank_acl` grants, enforcing strict **Default-Deny** on extension-owned Bots (`BotRecord.owner.is_some()`), alongside named `StaticSlot`s and `BeforeInfer` hooks filterable by `BotPolicy`.
- **Tape-native lossless anchoring**: Treat the kernel's immutable `EventStore` as the sole raw episodic archive; store only high-signal structured indexes and exact `(stream_key, start_event_id..=end_event_id)` pointers so original transcripts remain losslessly retrievable via `event.list` without fragile pre-compaction flushes.
- **Out-of-the-box local CPU semantic recall & declarative hot-reload config**: Provide zero-API-key multilingual (Chinese + English) dense embeddings via INT8 ONNX `Xenova/multilingual-e5-small` (`intfloat/multilingual-e5-small`, MIT, ~129 MiB disk / ~200 MB RAM, calibrated for E5's compressed `[0.70, 1.0]` InfoNCE cosine band) paired with an optional INT8 multilingual cross-encoder reranker (`cross-encoder/mmarco-mMiniLMv2-L12-H384-v1`, Apache-2.0, ~129 MiB disk; ~258 MiB combined when both enabled) for calibrated `[0, 1]` abstention gating, pure safe-Rust in-memory cosine scanning, non-blocking background download, and graceful lexical/graph fallback while downloading. Expose all tunable knobs (`mode`, `model` via `oracle_models`, `embedder`, `reranker`, `hf_endpoint`, debounce/idle/recency caps) through [0012](0012-declarative-extension-configuration-and-lifecycle.md)'s declarative `[config]` schema (`reload = "hot"`, all defaulted so installs start immediately without `NeedsConfig` blocking, while future optional external providers or secrets plug cleanly into `visible_when` + `ext.vault`).
- **Unified `OracleHost` metering and pluggable storage seam**: Route all background extraction, conflict resolution, and compilation inference through `inference.generate` (`utility_model`) under `ExtensionInferenceGuardrails`, while isolating persistence and retrieval behind a clean `MemoryBackend` trait so optional external sidecar adapters (such as MIT-licensed Hindsight) remain cleanly pluggable later without coupling V1.

## Considered Options

1. **Standalone `extensions/memory` (`om-ext-memory`) with tape-native bi-temporal SQLite + Hindsight 3-tier epistemic / `bank` + `tags` model + `bot_bank_acl` (Default-Deny for extension Bots) + CJK-bigram FTS5 + hub-damped spreading activation + local CPU ONNX INT8 `multilingual-e5-small` & optional `mmarco-mMiniLMv2` reranker + three-cadence (Hot/Warm/Cold) lifecycle + 4-tool surface + `MemoryBackend` trait seam** (Chosen)
2. **Thin Rust bridge wrapping an external open-source memory sidecar (Vectorize Hindsight, Zep Graphiti, Mem0, or EverMemOS) as the sole backend**
3. **Plain Markdown workspace files with `memory_search` / `memory_get` and pre-compaction flush (OpenClaw-style) or MCP-only memory attachment**
4. **Built-in memory subsystem compiled directly into `crates/kernel` and `oms`**

## Decision Outcome

Chosen option: **Option 1** — build `extensions/memory` (`om-ext-memory`: `extension.toml` + `oms-ext-memory` + `om-memory`) on `crates/sdk` as a **tape-native, sleep-time consolidated, dual-tier cognitive memory extension** with a built-in zero-infra SQLite + local ONNX backend behind a clean `MemoryBackend` seam:

1. **Three-layer tape-native data model (SQLite in private `0700` storage)**:
   - **L0 Compiled Mental Models (`mental_models`)**: Pre-computed standing summaries compiled asynchronously per bank pattern with persisted per-model `max_bytes` ceilings and projected to named kernel `StaticSlot`s strictly within the `16 KiB` extension quota (default seeded slots: `ext:memory:self_private` with `AgentExposure::Foreground` `<= 6 KiB` / `6_144 B`, `ext:memory:peer_profiles` over `peer/*` with `AgentExposure::Foreground` `<= 6 KiB` / `6_144 B`, and `ext:memory:self_prefs` with `AgentExposure::Both` `<= 2 KiB` / `2_048 B`, leaving `2 KiB` free headroom for custom operator-configured models via `memory.model.{set,delete}`; additional bank-backed slots remain filterable via `BotPolicy.static_slots`).
   - **L1 Bi-Temporal Epistemic, Entity, and Graph Layer (`memories`, `memories_fts`, `memory_evidence`, `entities`, `entity_aliases`, `memory_edges`, `bot_bank_acl`, `memory_meta`)**: Hindsight's 3-tier epistemic `kind` (`world`, `experience`, `observation`) with free-form `tags_json`, semantic-free hierarchical `bank` paths (default single-user conventions: `self/private`, `self/prefs`, `self/projects/<name>`, `work/<team>`, `shared/<topic>`, `bot/<id>`; future extensions freely introduce `share/*` or `peer/<machine_id>` with zero schema changes), truthful provenance (`origin: explicit | extracted`, `source_actor`), bi-temporal intervals (`valid_from_ms`, `valid_to_ms`, `superseded_by`, `ingested_at_ms`), CJK-bigram + Latin FTS5 indexing, reversible alias resolution, all four Hindsight graph edge families (`entity`, `temporal`, `semantic`, `causal`, plus `supersedes`), model-versioned `embedding` BLOBs scanned in pure safe Rust (`<2 ms` at 10k items), and an in-memory adjacency index for hub-damped spreading activation.
   - **L2 Lossless Tape-Anchored Episodes (`episodes`, `stream_cursors`)**: Per-stream durable `last_event_id` cursors and idempotent episode summaries pointing directly to immutable kernel `EventStore` spans `(stream_key, start_event_id..=end_event_id)`.
2. **Three-cadence runtime lifecycle (Hot / Warm / Cold)**:
   - **Hot Path (`BeforeInfer`, zero LLM)**: Automatic `Zone 3A` injection via named `BotPolicy`-filterable hooks (`recall_self`, `recall_shared`, `recall_bot`, sharing a per-turn memoized query embedding so ONNX runs at most once per turn), combining trivial-ack fast-skip, weighted sliding-window coreference expansion (`0.75 * curr + 0.25 * window` on short/anaphoric inputs fed by `Signal::EventAppended`), hard `bot_bank_acl` isolation (Default-Deny on `BotRecord.owner.is_some()`), pre-gated 4-way RRF fusion (BM25 + dual-seeded hub-damped spreading activation + temporal filter & gentle configurable `recency_alpha` + model-calibrated local dense vector), local cross-encoder calibrated abstention gating, and byte-budgeted packing carrying lossless pointers.
   - **Warm Path (`SignalBus` Observer, `utility_model`)**: Cursor-resumable, bounded-chunk background extraction (`auto` / `sleep_only` / `explicit_only` modes) with an O-Machine Tape Formatter (rendering Foreground `send` calls as human-visible replies, anchoring relative dates strictly to `Event::created_at`, injecting read-only prior context turns, and stripping `memory__*` calls/results to prevent self-echo amplification), transcript-scoped entity pre-blocking, write-time near-duplicate reinforcement, automatic 4-edge weaving, configurable debounced Foreground batching, and milestone-gated Bot extraction strictly on `BotStatusChanged { Idle | Closed | Failed }` writing exclusively into the Bot's granted write banks.
   - **Cold Path (Sleep-Time `Dreamer`, `utility_model`)**: Configurable idle-triggered, scheduled, or on-demand (`memory.dream`) consolidation performing reasoning-first conflict detection (filtering hypotheticals/jokes and protecting `origin = explicit` facts from unverified `extracted` overrides) with bi-temporal `valid_to_ms` supersession, reversible entity consolidation, observation clustering against memory rot, diff-gated `StaticSlot` recompilation, and `memory.*` custom signal emission.
3. **Out-of-the-box local CPU embeddings & optional cross-encoder reranker (`Embedder` / `Reranker` traits)**:
   - Default `LocalOnnxEmbedder` runs INT8-quantized `Xenova/multilingual-e5-small` (`intfloat/multilingual-e5-small`, 384-dim, MIT, ~129 MiB) and optional `LocalOnnxReranker` runs INT8-quantized `cross-encoder/mmarco-mMiniLMv2-L12-H384-v1` (Apache-2.0, ~129 MiB; ~258 MiB combined) via statically linked ONNX Runtime (`ort = "=2.0.0-rc.10"` / ORT 1.22 for Ubuntu 22.04 and Debian Bookworm ABI compatibility + pure-Rust `tokenizers`), downloaded lazily in the background with SHA-256 verification and automatic mirror probing (`https://huggingface.co` vs `https://hf-mirror.com`, overridable via `hf_endpoint` / `OMACHINE_MEMORY_HF_ENDPOINT` / `HF_ENDPOINT`). Startup succeeds immediately using lexical/graph/temporal fallback and hot-activates vector/rerank recall plus async backfill once cached.
4. **Minimal 4-tool surface, Control RPC, Custom Signals, Diagnostics, and CLI**:
   - Capabilities (`group = "memory"`, `exposure = AgentExposure::Both`): `recall`, `drill_down`, `remember` (ACL-governed bank writes), and `forget` (`Foreground`-only actor guard via `ctx.actor()`, optionally hidable via `BotPolicy`).
   - Control service (`control_provide = ["memory"]`) serving `om-memory` (`om memory ...`, including `explain` per-channel score diagnostics and `acl` bank-grant management) and sibling extensions (such as `extensions/scheduler` or future peer/social extensions) via Channel 1 `control_call`, paired with Channel 2 `signal_emit = ["memory"]` broadcasts.
   - Declarative-only scope: Procedural workflows remain owned by `SkillRegistry`; prospective timers remain owned by `extensions/scheduler`.

### Positive Consequences

- **True out-of-the-box personal deployment**: Installs as a single hot-pluggable bundle via `om ext install memory` with ~200 MB active RAM (or ~25 MB with `embedder = "disabled"`), zero Docker/database provisioning, zero extra embedding API keys, and automatic inclusion in `oms backup`.
- **Future-proof decoupling**: Pure semantic-free `bank` paths + `bot_bank_acl` + Default-Deny for extension-owned Bots integrate seamlessly with `BotPolicy` and future multi-machine peer/trust-tier extensions without schema migrations or social logic inside `extensions/memory`.
- **100% alignment with O-Machine's unique primitives**: Exploits `AgentExposure` on `StaticSlot`, `SignalBus` tri-channel isolation, unforgeable `ctx.actor()`, `OracleHost` `utility_model` metering/guardrails, and immutable `EventStore` lossless replay.
- **License and safety hygiene**: Preserves workspace `MPL-2.0` compatibility (MIT/Apache-2.0 dependencies only, zero AGPL-3.0 contagion) and `unsafe_code = "forbid"` in all repository code.

### Negative Consequences

- Linking ONNX Runtime increases the standalone `oms-ext-memory` binary size (~35–50 MB) and requires a one-time ~129 MiB (embedder only) to ~258 MiB (embedder + reranker) background model download on first run (isolated strictly to the extension binary; `oms` and `om` remain unaffected).
- Extraction, conflict-supersession, and mental-model compilation prompts must be authored, tested, and maintained in-repo rather than delegated to an upstream black-box service.
- Pure in-memory safe-Rust vector scanning targets personal-agent scale (up to ~50k–100k memories, `<10 ms` scan); multi-million-row enterprise corpora would require plugging in an indexed backend via `MemoryBackend`.

## Pros and Cons of the Options

### Option 1: Standalone `extensions/memory` with Built-In Bi-Temporal SQLite + Local ONNX INT8 + `MemoryBackend` Seam

- Good, because it achieves zero external infrastructure, zero embedding API key setup, unified `OracleHost` billing, semantic-free `bank` + `bot_bank_acl` isolation aligned with `BotPolicy`, tape-native lossless drill-down, and KV-cache preservation while staying cleanly extensible via `MemoryBackend`.
- Bad, because it owns extraction/consolidation prompt engineering in-repo and adds ONNX Runtime packaging weight to `oms-ext-memory`.

### Option 2: External Heavy Memory Sidecar (Hindsight / Graphiti / Mem0 / EverMemOS) as Sole Backend

- Good, because systems like Hindsight (MIT) and Graphiti (Apache-2.0) ship mature upstream retrieval and reflection pipelines.
- Bad, because external stacks require Docker + Python + 4–8 GB RAM (PostgreSQL/pgvector, Neo4j/FalkorDB, or 4-middleware suites), bypass `OracleHost` routing and billing with duplicate LLM/embedding API keys, sit outside `oms backup`, break single-binary `om ext install`, and still require building the entire O-Machine `SignalBus` / `BeforeInfer` / `StaticSlot` / Bot ACL orchestration layer anyway.

### Option 3: Plain Markdown Files + `memory_search`/`memory_get` + Pre-Compaction Flush (or MCP-Only Attachment)

- Good, because plain Markdown files are trivially inspectable and MCP memory servers require zero custom extension code.
- Bad, because pre-compaction flushes are unreliable under pressure, flat files lack bi-temporal conflict supersession and structured Bot ACL isolation, and MCP-only attachment lacks `SignalBus` background ingestion, `BeforeInfer` automatic recall, and `StaticSlot` core mental models.

### Option 4: Built-In Memory Compiled Directly into `crates/kernel` / `oms`

- Good, because in-process access avoids loopback WebSocket IPC (~0.2 ms) and ships with zero extension install step.
- Bad, because it violates [0008](0008-extension-plane-and-hot-plug-architecture.md)'s pure microkernel boundary, bloats `oms` with ML runtime dependencies (ONNX Runtime), prevents hot-reloading or swapping memory implementations independently, and widens crash/OOM blast radius.

## Links

- Owning spec: [0016 — First-Party Cognitive Long-Term Memory Extension (`extensions/memory`)](../specs/0016-memory-extension.md)
- Related ADRs: [0005 — Unified `run_turn` runtime, three-timeline isolation, and stateful `Bot` architecture](0005-unified-runtime-and-bot-architecture.md), [0008 — Unified `ExtensionPlane`, `5 Upcalls × 9 Syscalls` contract, and hot-pluggable out-of-process extensions](0008-extension-plane-and-hot-plug-architecture.md), [0009 — Standalone `extensions/workspace` execution extension](0009-workspace-extension-architecture.md), [0011 — Unified `Signal` bus (`Observe` → `Signal`), tri-channel blast-radius isolation, and asynchronous inter-extension Pub/Sub](0011-unified-signal-bus-and-inter-extension-pubsub.md), [0012 — Declarative extension configuration (`[config]` / `[[config.fields]]`), isolated `ext.vault` storage, and `NeedsConfig` lifecycle](0012-declarative-extension-configuration-and-lifecycle.md)
- External design references & provenance:
  - Vectorize Hindsight (*Hindsight is 20/20: Building Agent Memory that Retains, Recalls, and Reflects*, `arXiv:2512.12818`, MIT): https://arxiv.org/abs/2512.12818
  - Zep / Graphiti (*Zep: A Temporal Knowledge Graph Architecture for Agent Memory*, `arXiv:2501.13956`, Apache-2.0): https://arxiv.org/abs/2501.13956
  - Letta / UC Berkeley (*Sleep-time Compute: Beyond Inference Scaling at Test-time*, `arXiv:2504.13171`): https://arxiv.org/abs/2504.13171
  - Mastra Observational Memory (Observer/Reflector & prompt-cache prefix stability): https://mastra.ai/docs/memory/observational-memory
  - LangMem (hierarchical namespace-partitioned agent memory): https://langchain-ai.github.io/langmem/
  - Anthropic (*Effective Context Engineering for AI Agents*): https://www.anthropic.com/engineering/effective-context-engineering-for-ai-agents
  - `intfloat/multilingual-e5-small` (MIT, 118M multilingual dense encoder): https://huggingface.co/intfloat/multilingual-e5-small
  - `cross-encoder/mmarco-mMiniLMv2-L12-H384-v1` (Apache-2.0, multilingual MiniLMv2 cross-encoder reranker): https://huggingface.co/cross-encoder/mmarco-mMiniLMv2-L12-H384-v1
