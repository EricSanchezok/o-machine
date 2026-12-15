# 0046 — CLI-First Capability Bridge (`om-call`), Group Prerequisites & Standalone-CLI Boundary

## Status

Accepted
Class: architecture

## Context and Problem Statement

As O-Machine extensions grew richer (browser automation, long-term memory, embodied game/robotic avatars, MCP servers), exposing every capability solely as a top-level LLM JSON tool created four compounding bottlenecks:

1. **Direct tool-schema bloat**: Low-frequency engineering, lifecycle, and administrative tools (such as 3D blueprint schemas, server login/logout, or batch inspection commands) consumed tens of kilobytes of static `Zone 0` / `Zone B0` tool definitions on every turn, diluting model attention on hot real-time actions.
2. **Forced LLM round-trips for loops, geometry, and monitoring**: Tasks that naturally belong in a 15-line Python or shell script — scanning a 2D terrain height matrix and fitting a structure, auditing 20 containers, batch-querying memory, or polling a condition in the background while an embodied avatar walks — previously forced sequential LLM turns or polluted `Timeline::Bot` with raw intermediate payloads.
3. **Missing capability-group dependency declarations**: While skills already supported `InterfaceRequirement` prerequisites ([0036](0036-conditional-skills.md)), a `CapabilityGroup` itself could not declare that it depends on another interface (such as `workspace@1.0` `exec`) on the same Bot, leaving Foreground to discover missing sibling mounts only after a Bot failed at runtime.
4. **Ambiguity between standalone external CLIs and O-Machine Extensions**: Without an explicit architectural boundary, contributors risked either wrapping standard CLIs (`gh`, `aws`, `lark-cli`, `kubectl`) inside redundant O-Machine extensions or losing O-Machine's unified policy, lease, blob, and cross-node guarantees for stateful/vaulted capabilities.

## Decision Drivers

- **Keep `crates/kernel` 100% domain-agnostic**: Introduce only minimal, universal primitives (`CapabilityGroup.requires`, `InvocationSurface::{Direct, CliOnly}`, `SyscallScope::CapabilityInvoke`) with zero domain-specific logic or hard-coded extension names.
- **Zero-pollution, high-throughput script composition**: Allow workspace shell and Python scripts to invoke any capability already authorized on the owning Bot through the exact same kernel schema validation, `Resource` leases, and hooks, while bypassing `Timeline::Bot` event appends and keeping `1 MiB` structured JSON payloads intact.
- **Least-privilege per-process security**: Never expose long-lived Control Plane tokens inside workspace child processes; bind every Unix `exec` child to a per-process `0600` Unix Domain Socket verified via kernel `peer_cred().uid()` with zero secrets in child env (and Windows to an auth-first 64-byte stack-buffered loopback TCP handshake), revoked automatically on exit or kill, and enforce mounted-Bot proof on the kernel.
- **Crisp two-class boundary for external CLIs**: Preserve standalone CLI + Skill workflows for stateless/upstream CLI tools while giving stateful, cross-node, or vaulted O-Machine capabilities a first-class CLI surface via `om-call`.

## Considered Options

1. **Generic `CapabilityGroup.requires` + `InvocationSurface::{Direct, CliOnly}` + multicall `om-call` bridge in `extensions/workspace` (`SyscallScope::CapabilityInvoke`)** — keep hot tools on `Direct`, move cold/scriptable tools to `CliOnly` (gated on `workspace@1.0` `exec`), expose every mounted Bot capability to child processes over a per-process `0600` UDS (Unix) / auth-first TCP (Windows) framed bridge with `-o json`, `@file.json`, compact coordinates, `--blob-file`, `--save-blobs`, `om-call notify`, and default-on `notify_on_exit`, while leaving standalone external CLIs (`gh`, `lark-cli`, `aws`) directly inside `workspace` + Skill.
2. **Rewrite every O-Machine extension (including Embodied/Minecraft, Memory, Browser) as standalone CLIs installed inside `workspace`** — eliminate `CapabilityGroup` tool invocation for extensions and have each service ship its own CLI binary, auth config, and transport.
3. **Inject a Python/TypeScript SDK library and raw `OMACHINE_TOKEN` into workspace processes** — let scripts call `oms` Control Plane HTTP endpoints directly using a scoped token without a loopback proxy or multicall CLI.
4. **Keep all tools as direct LLM JSON tools and add ad-hoc server-side composite tools** — add specialized macro tools (e.g., `watch_until`, `design_from_terrain`) directly into each extension instead of enabling script composition.

## Decision Outcome

Chosen option: **Option 1 — Generic `CapabilityGroup.requires` + `InvocationSurface::{Direct, CliOnly}` + multicall `om-call` bridge in `extensions/workspace`**.

### Shipped architecture

- **Symmetric group prerequisites & `InvocationSurface` (`crates/proto`, `crates/kernel`)**:
  - `CapabilityGroup.requires: Vec<InterfaceRequirement>` mirrors `Skill.requires` ([0036](0036-conditional-skills.md)). `CapabilityRegistry` performs fixed-point pruning across mounted Bot groups, annotates `[requires groups: ...]` on Foreground's `# Delegatable Bot Capability Groups`, and rejects incomplete explicit `spawn`/`patch_bot` group lists with `[missing_prerequisite]`.
  - `CapabilitySpec.surface` supports `Direct` (default: mounted as an LLM JSON tool and callable via `om-call`) and `CliOnly` (omitted from LLM JSON schemas, listed in `GroupInstructions.cli_capabilities`, callable via `om-call`). Registration fails closed unless a `CliOnly` group is `AgentExposure::Bot` and requires `workspace@1.0` (`exec`).
- **Least-privilege `SyscallScope::CapabilityInvoke` & zero-tape `CliBridge` (`crates/kernel`, `crates/gateway`)**:
  - `capability.bot_list`, `capability.bot_invoke`, and mounted-Bot `bot.talk` verify that the target Bot is neither `Closed` nor `Cancelled` and actively mounts the calling extension (`bot_mounts_extension`), preventing a workspace node from invoking capabilities on unrelated Bots, resurrecting stopped Bots, or holding global `BotControl`.
  - `capability.bot_list` and `resolve_for_caller(CliBridge)` block `workspace@1.x` `exec`/`proc`, `kernel.talk`, and calling-extension self-reentry. `execute_bot_capability` propagates `InvocationChannel::CliBridge`, links `BotPool` cancellation, bounds `Resource` lease acquisition, uses `MAX_CLI_BRIDGE_INLINE_BYTES = 1 MiB`, and writes zero events to `Timeline::Bot`.
- **Single-binary multicall `om-call`, per-process `0600` UDS bridge & default-on `notify_on_exit` (`extensions/workspace`)**:
  - `oms-ext-workspace` dispatches `argv[0] == "om-call"` synchronously before Tokio startup, talking over length-prefixed `[u32 BE len][UTF-8 JSON]` frames on a per-process `0600` UDS (`OMACHINE_CALL_SOCKET` + `peer_cred().uid()`, zero child secrets on Unix; auth-first 64-byte stack-buffered TCP on Windows). `CallSessionLease` revokes access immediately on exit or kill before `kill_grace`, supporting single-connection reuse, 5s `List` caching, `-o json`, `@file.json`, compact `x,y,z` coords, workspace-confined `--blob-file` / `--save-blobs`, `om-call notify`, and token-bucket rate limiting.
  - `exec` defaults `notify_on_exit` to `true` for backgrounded / auto-backgrounded processes with boot-nonce idempotency keys and `proc(wait_ms)` / `proc(kill=true)` deduplication, enabling zero-token background watchers that wake the Bot cleanly on finding or completion.
- **Inline attachment `blob_id` preservation (`crates/oracle`) & Embodied passthrough (`extensions/embodied`)**:
  - `crates/oracle` prepends a deduplicated `[attachment blob_id=... mime=... name=...]` header before every inlined binary part across all 4 wire protocols and wraps `untrusted_*` `Part::Data` payloads in XML boundary tags.
  - `extensions/embodied` validates and forwards `BodyHandshake.requires` and multi-file `BodySkillSpec.files`, preserves `BodyToolPart::Json` as `Part::Data`, skips `BrainCallGuard` on `InvocationChannel::CliBridge`, cancels in-flight Cerebellum steps on `BrainToolActive`, and resumes System-1 immediately after `CliBridge` or out-of-turn actuating calls.

### Two-class boundary: standalone CLIs vs O-Machine Extensions + `om-call`

Future contributors and operators MUST follow this explicit boundary:

1. **Standalone external CLIs (`lark-cli`, `gh`, `aws`, `kubectl`, `git`, `ffmpeg`, etc.) stay standalone CLIs + Skills inside `workspace`**:
   - Never wrap a mature standalone CLI inside an O-Machine Extension just to route it through `om-call`.
   - Install the CLI in the workspace environment and pair it with a Skill declaring `requires: [{ interface: "workspace@1.0", operations: ["exec"] }]` (see [0036](0036-conditional-skills.md)).
2. **Use an O-Machine Extension (`Direct` + `CliOnly` via `om-call`) when capabilities require O-Machine runtime guarantees**:
   - Capabilities that hold **persistent real-time sessions or physical/avatar control** (Embodied Bodies, Browser tabs),
   - Capabilities that require **cross-node routing or central cloud state** (Memory, Scheduler, Todo, MCP gateways running on `oms` rather than the coding node),
   - Capabilities that need **centralized vault credentials, kernel `Resource` leases, `BotPolicy` ACL enforcement, or zero-base64 `BlobStore` attachments** without exposing raw upstream secrets inside the untrusted workspace sandbox.
   - Inside such an extension, keep **low-latency hot primitives on `Direct`** and place **cold, schema-heavy, lifecycle, or batch-scriptable commands on `CliOnly`** (with `requires: [workspace@1.0 (exec)]`).

## Pros and Cons of the Options

### Option 1: Generic `requires` + `CliOnly` + `om-call` loopback bridge

- Good, because `crates/kernel` remains 100% domain-agnostic while cutting Minecraft Bot direct tool schema bytes by >52% (12 -> 3 direct tools) and enabling zero-token background watchers and Python geometry/audit pipelines.
- Good, because all `om-call` invocations inherit kernel schema validation, `BotPolicy` enforcement, `Resource` leases, hooks, and cancellation automatically without duplicating auth or transport per extension.
- Good, because child processes never receive long-lived `oms` tokens and tokens vanish immediately on process exit.
- Bad, because `extensions/workspace` maintains a compact length-prefixed UDS/TCP bridge and multicall CLI entrypoint.

### Option 2: Rewrite all extensions as standalone CLIs inside `workspace`

- Good, because every tool would look like an ordinary Unix CLI.
- Bad, because it fractures security and architecture: every extension would need its own workspace credential distribution, lose cross-node routing (remote macOS/Linux workspace nodes calling cloud-hosted `memory`/`embodied`), bypass kernel `Resource` leases and `BotPolicy`, and break workspace-free Bots.

### Option 3: Inject raw `OMACHINE_TOKEN` and a Python/TS SDK into workspace children

- Good, because it avoids the loopback HTTP bridge.
- Bad, because exposing a Control Plane bearer token inside untrusted shell processes breaks least-privilege isolation, makes per-process revocation and workspace-confined `--blob-file` checks far harder, and forces every language runtime to ship a separate SDK instead of one zero-dependency `om-call` binary.

### Option 4: Direct-only tools with bespoke composite macro tools per extension

- Good, because no workspace bridge is required.
- Bad, because every new user workflow (terrain fitting, warehouse auditing, custom condition watching) would demand a bespoke hard-coded tool in every extension, worsening schema bloat and still failing novel combinations.

## Links

- Implementation specification: [0040 — CLI-First Capability Bridge, Capability Group Prerequisites & `CliOnly` Surface](../specs/0040-cli-first-capability-bridge-and-group-prerequisites.md)
- Workspace execution extension: [0009 — Standalone `extensions/workspace` execution extension](0009-workspace-extension-architecture.md)
- Symmetric least-privilege extension authorization: [0017 — Symmetric least-privilege extension authorization](0017-symmetric-extension-authorization-and-external-sidecars.md)
- Surface-driven prompts & Agent-Native tool design: [0022 — Dynamic capability linking](0022-dynamic-capability-linking-and-surface-driven-prompts.md), [0023 — Agent-Native tool surface](0023-agent-native-tool-surface-and-output-projections.md)
- Embodied dual-brain extension & Turn-Scoped Yield: [0025 — Standalone `extensions/embodied` architecture](0025-embodied-extension-architecture.md), [0042 — Turn-Scoped S1/S2 Yield and Non-Actuating Tools](0042-embodied-turn-scoped-yield-release-and-single-option-short-circuit.md)
- Conditional skills (`InterfaceRequirement`): [0036 — Match skill prerequisites against mounted operations](0036-conditional-skills.md)
