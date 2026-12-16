# 0049 — Agent-Native Kernel Bot Orchestration Surface, Incremental `patch_bot`, Same-Lock Batch FIFO Ordering, and Typed `MountedScope`

## Status

Accepted
Class: architecture

## Context and Problem Statement

Foreground orchestrates long-lived specialist `Bot`s through six core kernel built-ins (`spawn`, `patch_bot`, `query_bots`, `talk`, `stop`, `close`) plus `<runtime_snapshot>` roster context. In real multi-turn production workloads, five structural friction points repeatedly caused under-provisioned Bots, silent empty-shell spawns, lost capabilities during updates, or intra-batch race conditions:

1. **`patch_bot` forced full replacement and deferred validation**: `groups`, `skills`, and `instructions` only accepted full replacements (making accidental capability wipes easy), `patch_bot` was classified as `CapabilityEffect::Deferrable` (hiding prerequisite/policy errors and post-patch receipts behind synthetic `staged` stubs in concurrent Foreground turns), its receipt omitted resulting `mounted_groups`/`mounted_skills`, it could not atomically wake/continue a Bot after patching, and Foreground's core protocol never mentioned it.
2. **Roster and `query_bots` blinded Foreground**: `<runtime_snapshot>` and `query_bots` list pages omitted each Bot's mounted groups/skills, `query_bots(bot_id)` omitted `instructions`, and `query_bots.cursor` exposed a raw nested `{ "updated_at": integer, "id": string }` timestamp object instead of an opaque string token.
3. **Silent empty-shell spawns and hidden skills**: `spawn` and `patch_bot` checked only regex syntax on `groups` and `skills`, silently accepting unknown/offline/Foreground-only group names, unknown skill names, and explicitly requested skills whose `requires` interfaces were not mounted.
4. **Intra-batch race on single-Bot mutations**: Only `patch_bot` declared `locks: ["bot:{bot_id}"]`; `stop`, `close`, and `talk` were lock-free, and `execute_batch` spawned all calls concurrently onto a `JoinSet` without preserving call order across overlapping locks.
5. **Actionable binary guidance in `read_blob`**: `read_blob` missed Office OOXML/archive/SQLite MIME types and hardcoded a `"pull_blob"` workspace suggestion even when invoked by Foreground (which has no workspace tools).

## Decision Drivers

- Keep the microkernel single-track with zero backward-compatibility shims, dead fallback paths, or duplicate policy summarizers.
- Uphold all seven Agent-Native surface laws (no hidden internal timestamp objects, zero dead suggestions, actionable self-healing errors, compact honest receipts, and zero silent broken states).
- Keep concurrent Foreground speculative execution fast for ordinary `send`/`talk`/`stop`/`close` while guaranteeing immediate, truthful feedback for configuration mutations (`spawn`, `patch_bot`).
- Preserve full intra-batch parallelism for lock-disjoint calls while eliminating scheduling races for lock-overlapping mutations emitted in the same assistant step.

## Considered Options

1. **Option 1 — Single-Track Agent-Native Overhaul: `MountedScope` on `BotSummary`, `Immediate` Incremental `patch_bot` with Optional Atomic Wakeup, Fail-Closed Group/Skill Validation, Opaque `query_bots` Cursor, and Same-Lock FIFO Ordering in `execute_batch` (Chosen)**
   - Hoist typed `MountedScope` (`All | AllowList | AllExcept | CustomPolicy`) into `proto::policy` and surface `mounted_groups` / `mounted_skills` directly on `BotSummary` (hydrated from existing SQLite `bots.policy_json` with zero schema migration), `<runtime_snapshot>`, `query_bots`, `spawn`, and `patch_bot` receipts.
   - Promote `patch_bot` to `CapabilityEffect::Immediate`, add mutually-exclusive incremental `add_groups`/`remove_groups`, `add_skills`/`remove_skills`, and `append_instructions`, require at least one configuration change, and support optional `text`/`blobs` delivered strictly after `bots.patch` commits.
   - Fail closed on unknown/Foreground-only groups (`[unknown_group]` / `[invalid_argument]`), unknown skills (`[unknown_skill]`), and unmet explicit skill prerequisites (`[missing_prerequisite]`) with visibility-safe fuzzy suggestions (`suggest_similar_names`) and roster-name `bot_id` typo hints.
   - Replace `query_bots.cursor` single-track with a URL-safe Base64 opaque string token and return bounded inline `instructions` (`<= 2048` UTF-8 bytes) on single-Bot `query_bots(bot_id)` lookups.
   - Align `bot:{bot_id}` / `bot:{to}` locks across `patch_bot`/`stop`/`close`/`talk` and chain colliding lock keys in FIFO `0..calls.len()` order inside `execute_batch`.
2. **Option 2 — Keep `patch_bot` `Deferrable` and Dual-Accept Both Object and String `cursor`**
   - Leave `patch_bot` buffered in `StagedActionBuffer` and preserve legacy object cursors alongside string cursors.
3. **Option 3 — Add Separate `grant_bot_groups` / `revoke_bot_groups` / `patch_and_talk` Tools**
   - Split incremental operations into additional top-level built-in tools instead of enriching `patch_bot`.

## Decision Outcome

Chosen option: **Option 1**, because it keeps the kernel built-in tool count fixed at 9, eliminates every silent failure mode and race condition along the shortest single-track path, and gives Foreground complete live visibility over Bot capabilities without extra discovery round-trips.

## Pros and Cons of the Options

### Option 1 — Single-Track Agent-Native Overhaul (Chosen)

- **Good**: Zero tool bloat (still 9 kernel built-ins) while making `patch_bot` symmetric with `spawn` and safe for incremental evolution.
- **Good**: Immediate validation and true `mounted_groups`/`mounted_skills` receipts prevent Foreground from falsely telling the user a capability was granted when `patch_bot` fails at commit flush.
- **Good**: Single `MountedScope` projection in `crates/proto` eliminates duplicated policy-summary code across `kernel` and `apps/homie` and fixes multi-layer dimension accuracy.
- **Good**: FIFO same-lock chaining in `execute_batch` protects every locked capability across the entire ecosystem (`[stop, patch_bot, talk]`, browser tabs, embodied bodies) without reducing concurrency for lock-disjoint calls.
- **Neutral**: `patch_bot` triggers the Foreground `ImmediateBarrier` under speculative concurrency; configuration updates are low-frequency compared to `send`/`talk`, so throughput impact is negligible.

### Option 2 — Keep `patch_bot` `Deferrable` and Dual Cursors

- **Bad**: Models receive synthetic `"staged"` stubs on `patch_bot`, deferring `[unknown_group]` and `[missing_prerequisite]` until after the model has already drafted its user reply.
- **Bad**: Dual-format `cursor` violates pre-1.0 single-track discipline and preserves raw epoch millisecond exposure.

### Option 3 — Separate Top-Level Built-In Tools

- **Bad**: Inflates every Foreground turn's tool schema surface, fragments Bot lifecycle semantics across redundant tools, and weakens atomic patch-then-wake guarantees.

## Links

- [0019 — Unified semantic capability error architecture](0019-semantic-capability-error-architecture.md)
- [0023 — Agent-Native tool surface, per-entry exposure narrowing, and hybrid output projections](0023-agent-native-tool-surface-and-output-projections.md)
- [0030 — Concurrent Foreground Trajectory Execution](0030-concurrent-foreground-trajectory-execution.md)
- [0036 — Match skill prerequisites against mounted operations](0036-conditional-skills.md)
- [0046 — CLI-First Capability Bridge (`om-call`), Group Prerequisites & Standalone-CLI Boundary](0046-cli-first-capability-bridge-and-group-prerequisites.md)
