# Foundational protocol and domain data contracts (`crates/proto`)

Artifact-Version: 1
Status: Implemented

## Intent

Define O-Machine's zero-dependency Rust protocol and domain data contracts in `crates/proto` so the cloud microkernel, infrastructure drivers, CLI, remote capability nodes, and cross-language clients share one unambiguous, type-safe, zero-copy wire and persistence vocabulary without runtime or transport coupling.

Non-goals: async storage/inference traits, network I/O, or database drivers (owned by `crates/kernel`, `crates/storage`, `crates/oracle`, and `crates/gateway`).

## Contract

1. **Zero-allocation validated identifiers (`proto::id`)**:
   - `SourceId`, `BlobId`, `BotId`, `MachineId`, and `ExtensionId` wrap `Arc<str>` (`#[repr(transparent)]`) so cloning across snapshots, events, and resource lock tables is `O(1)` atomic reference counting and `HashMap<Id, _>` supports zero-allocation `&str` lookup via `Borrow<str>`.
   - Construction (`new` / `TryFrom`) and JSON deserialization reject empty or whitespace-only strings (`MachineId` enforces `om1_` + 52 canonical lowercase RFC 4648 base32 characters and provides bijective `from_sha256_bytes` / `to_sha256_bytes`; `ExtensionId` enforces `1..=30` kebab-case `[a-z0-9-]`, forbidding `_`, `--`, and reserved CLI/control/system IDs, with `source_id()` -> `"ext:<id>"` and `owns_source_id()` matching `"ext:<id>"` and `"ext:<id>:*"` sub-channels) with `IdError`; JSON serialization emits plain strings (`#[serde(transparent)]`).
2. **MCP-aligned `CapabilityGroup`, collision-free `<group>__<tool>` encoding (`proto::capability`), and unified declarative `BotPolicy` (`proto::policy`)**:
   - `CapabilityGroup { name, exposure, claim, instructions, entries }` aligns 1:1 with MCP `2025-11-25` (`serverInfo.name`, `serverInfo.description`, `InitializeResult.instructions`, and `tools/list`), with `CapabilityExposure { Foreground, Bot (default), Both }` enforcing Stage-1 kernel mounting isolation.
   - `proto::policy` defines one generic pure-data `PolicyRule<S> { All { deny }, AllowOnly { allow, deny } }` (`MAX_POLICY_SELECTORS = 256`) shared across three symmetrical selectors (`CapabilitySelector::{Tool, Group, Source}`, `HookSelector::{Hook { owner, hook_id }, Owner}`, `SlotSelector::{Slot, Source}`) inside named `BotPolicyLayer` entries in `BotPolicy { layers, in_roster }` (`MOUNT_POLICY_LAYER = "mount"`, `MAX_POLICY_LAYERS = 32`), folding empty layers on `normalize()` and enforcing `#[serde(deny_unknown_fields)]` across `BotPolicy`, `BotPolicyLayer`, `BotPolicyPatch`, and `BotPatch`.
   - `encode_capability_name` and `decode_capability_name` bijectively map external `(group, tool)` pairs (`group <= 30`, `tool <= 32`) into provider-safe `<= 64`-char `<group>__<tool>` names while keeping reserved `"kernel"` built-ins bare; `namespace_remote_group` guarantees zero collisions across both canonical `<kind>:<kebab-slug>` sources and non-canonical/overlong names via deterministic FNV-1a disambiguation.
3. **Three-timeline `EventStream` & binary safety boundary (`proto::event`)**:
   - `EventStream` partitions `Event` rows across three strictly disjoint timelines (`Foreground`, `Bot(BotId)`, and `Channel(SourceId)`).
   - `BlobData { mime, name, bytes: Bytes }` provides `O(1)` reference-counted binary slicing and intentionally omits `serde::Serialize` and `serde::Deserialize` so binary assets cannot be accidentally JSON-encoded as byte integer arrays.
4. **Pure serializable contracts & optional edge features (`proto::{permissions, identity, pairing, extension, hook, observe, actor, cancel, policy, telemetry, oracle, store, runtime, control, wire, compat}`)**:
   - Tagged enums (`EventStream`, `Part`, `EventKind`, `DataClientFrame`, `StreamFrame`, `DataServerFrame`, `ExtensionClientFrame`, `ExtensionServerFrame`) use flat internal tagging `#[serde(tag = "type", rename_all = "snake_case")]` over struct/map payloads (`DataClientFrame::Send` carries `{ idempotency_key, parts, priority, meta }` with `Priority::High` default so `Source` identity and `meta["label"]` stay server-authoritative on `DataSession`; `ExtensionClientFrame::Register` carries `ExtensionRegistration { protocol_version, source, capability_groups, hooks, observe, control_namespaces }`; `ExtensionServerFrame` includes cross-platform graceful `Shutdown { reason }` and channel-attributed `ObserveLagged { channel: ObserveChannel, skipped }`).
   - `proto::permissions` defines `PlaneAccess`, `UpcallKind`, `SyscallScope` (`Storage`, `TimelineSubmit`, `TimelineRead`, `BotControl`, `Prompt`, `Inference`, `Secrets`, `IdentitySign`), `ExtensionPermissions` (backed by `BTreeSet`s including `inference_models` with `allows_inference_model`), `TokenPolicy`, and `TokenSummary`; `proto::observe` defines `ObserveChannel::{Fact, Stream}` and `ObserveFilter::{wants_facts, wants_stream}`; `proto::identity` (plus optional `verify` feature `proto::identity::verify` for offline Ed25519 verification including `verify_identity_signature` over `DOMAIN_SOURCE_SIGN`) and `proto::pairing` define KERI-inspired identity, HSM domain-separated signing (`IdentitySignRequest`, `IdentitySignature`), and compact `om://p/<base64url>` pairing contracts; `proto::telemetry`, `proto::oracle`, `proto::store` (`BotRecord` / `BotSummary` / `BotQuery` with optional `owner: Option<SourceId>`, `BotPatch`, and `BotRecord::apply_patch`), `proto::runtime` (including `ExtensionInferenceGuardrails`), and `proto::control` provide shared pure-data DTOs so `gateway[client]`, `om`, and out-of-process extensions need zero `kernel` dependency; optional `cancel` feature provides `CancelToken`/`CancelGuard`.
   - `proto::extension` defines declarative `ExtensionManifest` (`extension.toml` Schema v1 with multi-arch `[runtime.targets.<os>-<arch>]` resolution, `current_platform_target()`, `BTreeSet` permissions, `<id>`/`<id>-*` namespace ownership, `inference_models` strict validation, and `is_forbidden_pass_env_key`), `ExtensionInstallRequest` (`expected_manifest_sha256`), and `ext.*` runtime DTOs (`ExtensionRuntimeState`, `ExtensionSummary`, `ExtensionDetail`, `ExtensionInstallResult`, `ExtensionRemoveResult`).
5. **Strict intra-crate DAG and workspace lints**:
   - Module dependency order inside `crates/proto` is strictly acyclic with zero runtime/async dependencies under `--no-default-features` (`verify` and `cancel` are strictly opt-in).
   - Workspace enforces `unsafe_code = "forbid"` and denies `unwrap_used`, `expect_used`, `todo`, `unimplemented`, and `dbg_macro`.

## Plan

1. Initialize root `Cargo.toml` workspace (`edition = "2024"`, `rust-version = "1.98"`) with workspace lints and `crates/proto`.
2. Implement `id.rs`, `capability.rs`, `event.rs`, `wire.rs`, and `lib.rs` in `crates/proto/src/`.
3. Lock wire schemas, `<group>__<tool>` bijective encoding, three-timeline schemas, and memory-sharing invariants with modular golden contract tests under `crates/proto/tests/unit/`.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo test --workspace --all-features`
- `node scripts/run-gates.mjs`

## Evidence

- Workspace manifest and lint gates: [Cargo.toml](../../Cargo.toml)
- Domain ID, permission, identity/verify, pairing, actor, cancel, capability group, declarative policy, hook, observe, extension manifest, shared DTO, three-timeline event, and three-plane wire contracts: [crates/proto/src/lib.rs](../../crates/proto/src/lib.rs), [crates/proto/src/id.rs](../../crates/proto/src/id.rs), [crates/proto/src/permissions.rs](../../crates/proto/src/permissions.rs), [crates/proto/src/identity/mod.rs](../../crates/proto/src/identity/mod.rs), [crates/proto/src/identity/verify.rs](../../crates/proto/src/identity/verify.rs), [crates/proto/src/pairing.rs](../../crates/proto/src/pairing.rs), [crates/proto/src/actor.rs](../../crates/proto/src/actor.rs), [crates/proto/src/cancel.rs](../../crates/proto/src/cancel.rs), [crates/proto/src/capability.rs](../../crates/proto/src/capability.rs), [crates/proto/src/policy.rs](../../crates/proto/src/policy.rs), [crates/proto/src/hook.rs](../../crates/proto/src/hook.rs), [crates/proto/src/observe.rs](../../crates/proto/src/observe.rs), [crates/proto/src/extension.rs](../../crates/proto/src/extension.rs), [crates/proto/src/telemetry.rs](../../crates/proto/src/telemetry.rs), [crates/proto/src/oracle.rs](../../crates/proto/src/oracle.rs), [crates/proto/src/store.rs](../../crates/proto/src/store.rs), [crates/proto/src/runtime.rs](../../crates/proto/src/runtime.rs), [crates/proto/src/control.rs](../../crates/proto/src/control.rs), [crates/proto/src/event.rs](../../crates/proto/src/event.rs), [crates/proto/src/wire.rs](../../crates/proto/src/wire.rs)
- Modular golden JSON wire contract and zero-copy invariant suite: [crates/proto/tests/unit/main.rs](../../crates/proto/tests/unit/main.rs), [crates/proto/tests/unit/id.rs](../../crates/proto/tests/unit/id.rs), [crates/proto/tests/unit/identity.rs](../../crates/proto/tests/unit/identity.rs), [crates/proto/tests/unit/capability.rs](../../crates/proto/tests/unit/capability.rs), [crates/proto/tests/unit/policy.rs](../../crates/proto/tests/unit/policy.rs), [crates/proto/tests/unit/extension.rs](../../crates/proto/tests/unit/extension.rs), [crates/proto/tests/unit/event.rs](../../crates/proto/tests/unit/event.rs), [crates/proto/tests/unit/wire.rs](../../crates/proto/tests/unit/wire.rs)
- Automated Rust + governance CI workflow: [.github/workflows/ci.yml](../../.github/workflows/ci.yml)
