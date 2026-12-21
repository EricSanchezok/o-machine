# CLI-First Capability Bridge, Capability Group Prerequisites & `CliOnly` Surface

Artifact-Version: 1
Status: Implemented

## Intent

Let specialist Bots compose mounted capabilities from shell and Python scripts inside `extensions/workspace` without inflating LLM tool schemas, polluting `Timeline::Bot` with intermediate loop steps, or blocking turns waiting on background conditions — while keeping the microkernel 100% domain-agnostic and establishing clean boundaries between direct LLM tools, `CliOnly` capabilities, and standalone external CLIs.

## Contract

1. **Inline Attachment `blob_id` Preservation & Untrusted Data Boundary (`crates/oracle`)**:
   - Every inlined `ResolvedPart::Binary` across Anthropic, OpenAI Chat, OpenAI Responses, and Gemini emits a single companion `[attachment blob_id=<id> mime=<mime> name=<name>]` text header (deduplicated for OpenAI Chat tool attachments) immediately before the inline media payload so models can forward received media to Bots (`spawn`/`talk`) or workspace tools (`pull_blob`) by exact `BlobId` without losing the identifier after inlining.
   - `Part::Data` entries whose `kind` starts with `"untrusted_"` are wrapped in `<{kind}>...</{kind}>` with closing-tag neutralization across all model protocols so untrusted Body JSON payloads cannot break out of prompt boundaries.
2. **Symmetric Group Prerequisites, `InvocationSurface` & `InvocationChannel` (`crates/proto`, `crates/sdk`, `crates/kernel`)**:
   - `CapabilityGroup.requires: Vec<InterfaceRequirement>` (mirrored on `CapabilityGroupMeta` and `CapabilityGroupSummary`) declares portable interface prerequisites required on the same actor for a group to be active.
   - `CapabilitySpec.surface: InvocationSurface` (`Direct` default, or `CliOnly`) declares whether a capability is injected into LLM JSON tool schemas (`Direct`) or omitted from LLM tool schemas and invoked via `om-call` (`CliOnly`).
   - `InvocationChannel::{DirectTool, CliBridge}` lives in `crates/proto` and is propagated on `ExtensionServerFrame::CapabilityInvoke` into `ExtensionCallContext::invocation_channel()` so extensions reliably distinguish direct LLM turns from workspace `om-call` invocations.
   - Fail-closed registration invariant (`proto::validate_capability_group_contracts`): any group declaring a `CliOnly` capability MUST have effective `AgentExposure::Bot` across all entries and include `workspace@1.0` (`exec`) in `requires`; no group may self-depend on its own `interface`.
   - Fixed-point prerequisite pruning (`CapabilityRegistry::prune_groups_fixed_point`) ensures groups whose prerequisites are absent on a Bot are excluded from its active surface; Foreground `spawn` and `patch_bot` fail closed on unknown/Foreground-only groups (`[unknown_group]` / `[invalid_argument]`), unknown skills (`[unknown_skill]`), and unmet group or explicit-skill prerequisites (`[missing_prerequisite]`) naming exact required groups, while `# Delegatable Bot Capability Groups` annotates `[requires groups: ...]` in static `Zone 0` (see [ADR 0049](../decisions/0049-agent-native-bot-orchestration-surface.md)).
   - Direct LLM calls to a `CliOnly` capability return `[cli_only_capability]` naming the actual mounted `workspace@1.0` `exec` tool and exact `om-call <alias> <tool> --help` invocation; `GroupInstructions.cli_capabilities` and `BotCapabilityEntry.alias` share one globally collision-free alias map from `proto::derive_cli_group_aliases`.
3. **Least-Privilege `SyscallScope::CapabilityInvoke` & Mounted-Bot Proof (`crates/proto`, `crates/kernel`, `crates/gateway`)**:
   - Adds `SyscallScope::CapabilityInvoke` (`"capability_invoke"`) authorizing three Control Plane RPCs strictly for non-`Closed`, non-`Cancelled` Bots that actively mount the calling extension (`bot_mounts_extension`):
     - `capability.bot_list` (`BotCapabilityListResponse`) — returns all active `Direct` and `CliOnly` capabilities mounted on `bot_id` (with kernel-computed `alias`), excluding `workspace@1.x` `exec`/`proc`, `kernel.talk`, and the calling extension's own capabilities to prevent recursive reentry.
     - `capability.bot_invoke` (`BotCapabilityInvokeRequest` / `BotCapabilityInvokeResponse`) — executes one mounted capability through the shared kernel `prevalidate_call(InvocationChannel::CliBridge)` -> `execute_call` pipeline (preserving JSON Schema validation, timeout-bounded `Resource` leases, `BeforeCapability`/`AfterCapability` hooks, and `BotPool` linked `CancelToken` cancellation on `stop`/`close`/disconnect, using a `1 MiB` inline ceiling and writing zero events to `Timeline::Bot`).
     - `bot.talk` (accepted under `BotControl` or mounted-Bot `CapabilityInvoke` for non-`Closed`/non-`Cancelled` Bots) — enables background workspace scripts to wake their owning Bot without granting global `BotControl` or resurrecting stopped Bots.
4. **Single-Binary Multicall `om-call`, Per-Process `0600` UDS Bridge & Default-On `notify_on_exit` (`extensions/workspace`)**:
   - `oms-ext-workspace` inspects `argv[0]` before starting Tokio; when invoked as `om-call`, it runs a fast pure-std synchronous CLI over length-prefixed `[u32 BE len][UTF-8 JSON]` frames reusing one connection per invocation.
   - On Unix (`#[cfg(unix)]`), each Bot `exec` process receives its own `0600` Unix Domain Socket (`OMACHINE_CALL_SOCKET`) inside its `0700` temp directory (falling back to a `0700` `/tmp/omc-<16hex>/s` dir when `sun_path` would exceed OS bounds) with kernel `peer_cred().uid()` verification and zero bearer secrets in child env; on Windows (`#[cfg(not(unix))]`), it uses an auth-first 64-byte stack-buffered loopback TCP handshake (`OMACHINE_CALL_URL` + `OMACHINE_CALL_TOKEN`). `CallSessionLease` revokes access and cancels in-flight bridge calls immediately on exit, `kill`, or lifetime expiry (before `kill_grace`).
   - Materializes `om-call` atomically inside private `0700` `<spool_dir>/.bin/om-call`, prepends it to child `PATH`, and gates `om-call` prompt/schema mentions on bridge + binary availability.
   - Supports `om-call list`, `om-call <group>`, `om-call <group> <tool> --help | --schema`, single-track `-o json` / `--output json` structured envelopes (`{ ok, capability, data, text, blobs }` / `{ ok: false, error: { code, message } }`), schema-driven `--kebab-case` (mapping to both `snake_case` and `camelCase`), recursive `anyOf`/`oneOf`, compact `x,y,z` coordinates, `--json <obj|@file|->`, `@file.json` on object/array flags, non-eager `-h`/`--schema` + `--`, `--blob-file field=path[;mime=...][;name=...]`, pre-validated `--save-blobs <dir>`, 5s per-session `List` cache, and `om-call notify <text> [--priority ...] [--blob-file ...]`, protected by per-process token-bucket rate limiters.
   - Adds `notify_on_exit: bool` (default `true`) on `exec` with boot-nonce-scoped idempotency keys (`ws:proc_exit:<boot_nonce>:<proc_id>`) and `proc(wait_ms)` exit deduplication (`active_proc_waiters`) so backgrounded processes wake their owning Bot cleanly without duplicate notifications on `proc(wait_ms)` observation or `proc(kill=true)`.
5. **Domain-Agnostic Embodied Passthrough, Multi-File `BodySkillSpec` & Channel-Aware S1/S2 Coordination (`extensions/embodied`)**:
   - Adds `BodyHandshake.requires: Vec<InterfaceRequirement>` (merged with `embodied@1.0` `attach` via shared `effective_body_group_requires`), validates it alongside `tool.effect.validate_patterns()` via `proto::validate_capability_group_contracts`, and forwards it into dynamic `ext_embodied_b_<slug>` groups.
   - Adds `BodySkillSpec.files: Vec<BodySkillFileSpec>` so external Bodies can mount complete multi-file skill trees (`SKILL.md`, `references/*`, executable `scripts/*`) atomically uploaded with extension-inferred MIME types and lexicographical path ordering.
   - Maps `BodyToolPart::Json` to `Part::Data { kind: "untrusted_body_json", payload }` with bounded aggregate inline budgets and `Cancelled` error propagation while binary/JSON `BodyToolPart::Media` frames upload zero-Base64 to `/v1/blobs`.
   - Uses `InvocationChannel` so `CliBridge` (`om-call`) calls never enter `BrainCallGuard` (preventing unread dialogue watermark corruption) and actuating `CliBridge` calls immediately restore `CerebellumActive` on completion instead of waiting for `MAX_TURN_RESERVATION_MS`; entering `BrainToolActive` cancels any in-flight Cerebellum step immediately.

## Plan

1. Emit companion `[attachment blob_id=...]` headers in `crates/oracle` across all four LLM protocols.
2. Add `InvocationSurface`, `CapabilityGroup.requires`, `SyscallScope::CapabilityInvoke`, `BotCapability*` DTOs, and shared validators/alias derivation in `crates/proto`.
3. Implement prerequisite pruning, `CliOnly` surface separation, `CliBridge` execution, and mounted-Bot Control Plane authorization in `crates/kernel` and `crates/gateway`.
4. Implement the loopback bridge, multicall `om-call` CLI, and default-on `notify_on_exit` inside `extensions/workspace`.
5. Forward `BodyHandshake.requires`, preserve structured `BodyToolPart::Json` as `Part::Data`, and add out-of-turn S1 immediate resume in `extensions/embodied`.
6. Refactor `@omachine/body-minecraft` (`o-machine-embodied`) onto single-track `requires: ["workspace@1.0"]`, 3 direct + 9 `cli_only` tools, and `query(kind="terrain", format="grid")`, then verify end-to-end with isolated live OMS + Minecraft acceptance.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo test --workspace --all-features`
- `node scripts/run-gates.mjs`
- `node scripts/release-version.mjs self-check`
- Cross-repo verification in `o-machine-embodied`: TS SDK, Python SDK, `om-body-check`, `@omachine/body-minecraft` tests, and repo gates
- Isolated local live OMS + Minecraft end-to-end acceptance with natural user prompts

## Evidence

- Inline attachment `blob_id` passthrough across 4 wire protocols: [media.rs](../../crates/oracle/tests/unit/media.rs), [anthropic.rs](../../crates/oracle/tests/integration/anthropic.rs), [gemini.rs](../../crates/oracle/tests/integration/gemini.rs), [openai_responses.rs](../../crates/oracle/tests/integration/openai_responses.rs)
- Proto contract & alias invariants: [capability.rs](../../crates/proto/tests/unit/capability.rs), [wire.rs](../../crates/proto/tests/unit/wire.rs)
- Kernel prerequisite pruning, `CliOnly` enforcement, and `CapabilityInvoke` ACL: [capability.rs](../../crates/kernel/tests/integration/capability.rs), [gateway.rs](../../crates/kernel/tests/integration/gateway.rs)
- Workspace `om-call` UDS bridge, CLI ergonomics, Seatbelt E2E, `--blob-file`/`--save-blobs`, `notify_on_exit`, `proc(wait_ms)` dedup, immediate kill revocation & rate limits: [call_bridge.rs](../../extensions/workspace/tests/integration/call_bridge.rs), [call_bridge.rs (unit)](../../extensions/workspace/tests/unit/call_bridge.rs)
- Embodied `BodyHandshake.requires` + `CliOnly` forwarding and out-of-turn S1 non-interference: [contract_and_config.rs](../../extensions/embodied/tests/unit/contract_and_config.rs), [grants.rs](../../extensions/embodied/tests/integration/scenarios/grants.rs)
- Architectural decision rationale & standalone-CLI boundary: [ADR 0046](../decisions/0046-cli-first-capability-bridge-and-group-prerequisites.md)
