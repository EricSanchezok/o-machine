# CLI-First Capability Bridge, Capability Group Prerequisites & `CliOnly` Surface

Artifact-Version: 1
Status: Implemented

## Intent

Let specialist Bots compose mounted capabilities from shell and Python scripts inside `extensions/workspace` without inflating LLM tool schemas, polluting `Timeline::Bot` with intermediate loop steps, or blocking turns waiting on background conditions — while keeping the microkernel 100% domain-agnostic and establishing clean boundaries between direct LLM tools, `CliOnly` capabilities, and standalone external CLIs.

## Contract

1. **Inline Attachment `blob_id` Preservation (`crates/oracle`)**:
   - Every inlined `ResolvedPart::Binary` across Anthropic, OpenAI Chat, OpenAI Responses, and Gemini emits a companion `[attachment blob_id=<id> mime=<mime> name=<name>]` text header immediately before the inline media payload so models can forward received media to Bots (`spawn`/`talk`) or workspace tools (`pull_blob`) by exact `BlobId` without losing the identifier after inlining.
2. **Symmetric Group Prerequisites & `InvocationSurface` (`crates/proto`, `crates/kernel`)**:
   - `CapabilityGroup.requires: Vec<InterfaceRequirement>` (mirrored on `CapabilityGroupMeta` and `CapabilityGroupSummary`) declares portable interface prerequisites required on the same actor for a group to be active.
   - `CapabilitySpec.surface: InvocationSurface` (`Direct` default, or `CliOnly`) declares whether a capability is injected into LLM JSON tool schemas (`Direct`) or omitted from LLM tool schemas and invoked via `om-call` (`CliOnly`).
   - Fail-closed registration invariant (`proto::validate_capability_group_contracts`): any group declaring a `CliOnly` capability MUST have effective `AgentExposure::Bot` and include `workspace@1.0` (`exec`) in `requires`; no group may self-depend on its own `interface`.
   - Fixed-point prerequisite pruning (`CapabilityRegistry::prune_groups_fixed_point`) ensures groups whose prerequisites are absent on a Bot are excluded from its active surface; Foreground `spawn` and `patch_bot` fail closed with `[missing_prerequisite]` naming exact required groups when an explicit `groups` list omits a prerequisite, while `# Delegatable Bot Capability Groups` annotates `[requires groups: ...]` in static `Zone 0`.
   - Direct LLM calls to a `CliOnly` capability return `[cli_only_capability]` with the exact `om-call <alias> <tool> --help` invocation; `GroupInstructions.cli_capabilities` surfaces short aliases computed by shared `proto::derive_cli_group_aliases`.
3. **Least-Privilege `SyscallScope::CapabilityInvoke` & Mounted-Bot Proof (`crates/proto`, `crates/kernel`, `crates/gateway`)**:
   - Adds `SyscallScope::CapabilityInvoke` (`"capability_invoke"`) authorizing three Control Plane RPCs strictly for non-`Closed` Bots that actively mount the calling extension (`bot_mounts_extension`):
     - `capability.bot_list` (`BotCapabilityListResponse`) — returns all active `Direct` and `CliOnly` capabilities mounted on `bot_id`, excluding `workspace@1.x` `exec`/`proc` to prevent recursive shell nesting.
     - `capability.bot_invoke` (`BotCapabilityInvokeRequest` / `BotCapabilityInvokeResponse`) — executes one mounted capability through the shared kernel `prevalidate_call(InvocationChannel::CliBridge)` -> `execute_call` pipeline (preserving JSON Schema validation, `Resource` leases, `BeforeCapability`/`AfterCapability` hooks, and `CancelToken`, using a `1 MiB` inline ceiling and writing zero events to `Timeline::Bot`).
     - `bot.talk` (accepted under `BotControl` or mounted-Bot `CapabilityInvoke`) — enables background workspace scripts to wake their owning Bot without granting global `BotControl`.
4. **Single-Binary Multicall `om-call` & Default-On `notify_on_exit` (`extensions/workspace`)**:
   - `oms-ext-workspace` inspects `argv[0]` before starting Tokio; when invoked as `om-call`, it runs a fast pure-std synchronous CLI over a per-daemon ephemeral loopback HTTP/1.1 bridge (`127.0.0.1:0`).
   - Materializes `om-call` outside macOS Seatbelt's extension deny tree (`<spool_parent>/bin/om-call`), prepends it to child `PATH`, and binds each spawned child process to a per-process 256-bit `Zeroizing` `OMACHINE_CALL_TOKEN` revoked immediately via RAII `CallSessionLease` on process exit.
   - Supports `om-call list [--json]`, `om-call <group> <tool> --help | --schema`, schema-driven `--kebab-case` flag coercion, `--json`, `--stdin`, `--data-only`, `--blob-file <field=path>` (cwd-relative, workspace-confined upload via `push_blob`), `--save-blobs <dir>` (cwd-relative, workspace-confined download via `pull_blob`), and `om-call notify <text> [--priority ...] [--blob-file ...]`, protected by per-process token-bucket rate limiters.
   - Adds `notify_on_exit: bool` (default `true`) on `exec` so backgrounded or auto-backgrounded processes wake their owning Bot automatically with exit code, elapsed time, and bounded output tail (`proc(kill=true)` suppresses spurious wakeups).
5. **Domain-Agnostic Embodied Passthrough & Out-of-Turn S1 Resume (`extensions/embodied`)**:
   - Adds `BodyHandshake.requires: Vec<InterfaceRequirement>`, validates it via `proto::validate_capability_group_contracts`, and forwards it into dynamic `ext_embodied_b_<slug>` groups alongside an automatic `embodied@1.0` (`attach`) prerequisite so Foreground never spawns a Body domain-tool Bot without lease-management capabilities.
   - Maps `BodyToolPart::Json` to `Part::Data { kind: "untrusted_body_json", payload }` with a `512 KiB` safety ceiling so machine-readable JSON grids flow losslessly through `CliBridge` (`om-call`) while kernel `offload_oversized_parts` keeps direct LLM turns bounded.
   - Tracks `BodySession.bot_turn_active` from `BotStatusChanged(Running | Idle | Failed | Cancelled)` and `BeforeInfer`: `read_only` / `non_actuating_tools` never pause System-1, and out-of-turn actuating calls while the Bot is `Idle` immediately restore `CerebellumActive` upon completion instead of waiting for `BRAIN_TURN_YIELD_CAP_MS`.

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
- Workspace `om-call` loopback bridge, Seatbelt E2E, `--blob-file`/`--save-blobs`, `notify_on_exit`, token revocation & rate limits: [call_bridge.rs](../../extensions/workspace/tests/integration/call_bridge.rs)
- Embodied `BodyHandshake.requires` + `CliOnly` forwarding and out-of-turn S1 non-interference: [contract_and_config.rs](../../extensions/embodied/tests/unit/contract_and_config.rs), [scenarios.rs](../../extensions/embodied/tests/integration/scenarios.rs)
- Architectural decision rationale & standalone-CLI boundary: [ADR 0046](../decisions/0046-cli-first-capability-bridge-and-group-prerequisites.md)
