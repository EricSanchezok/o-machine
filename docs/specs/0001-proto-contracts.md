# Foundational protocol and domain data contracts (`crates/proto`)

Artifact-Version: 1
Status: Implemented

## Intent

Define O-Machine's zero-dependency Rust protocol and domain data contracts in `crates/proto` so the cloud microkernel, infrastructure drivers, CLI, remote capability nodes, and cross-language clients share one unambiguous, type-safe, zero-copy wire and persistence vocabulary without runtime or transport coupling.

Non-goals: async storage/inference traits, network I/O, or database drivers (owned by `crates/kernel`, `crates/storage`, `crates/oracle`, and `crates/gateway`).

## Contract

1. **Zero-allocation validated identifiers (`proto::id`)**:
   - `SourceId`, `BlobId`, `BotId`, and `MachineId` wrap `Arc<str>` (`#[repr(transparent)]`) so cloning across snapshots, events, and resource lock tables is `O(1)` atomic reference counting and `HashMap<Id, _>` supports zero-allocation `&str` lookup via `Borrow<str>`.
   - Construction (`new` / `TryFrom`) and JSON deserialization reject empty or whitespace-only strings (`MachineId` additionally enforces `om1_` + 52 canonical lowercase RFC 4648 base32 characters and provides bijective `from_sha256_bytes` / `to_sha256_bytes`) with `IdError`; JSON serialization emits plain strings (`#[serde(transparent)]`).
2. **MCP-aligned `CapabilityGroup` and collision-free `<group>__<tool>` encoding (`proto::capability`)**:
   - `CapabilityGroup { name, exposure, claim, instructions, entries }` aligns 1:1 with MCP `2025-11-25` (`serverInfo.name`, `serverInfo.description`, `InitializeResult.instructions`, and `tools/list`), with `CapabilityExposure { Foreground, Bot (default), Both }` enforcing Stage-1 kernel mounting isolation.
   - `encode_capability_name` and `decode_capability_name` bijectively map external `(group, tool)` pairs (`group <= 30`, `tool <= 32`) into provider-safe `<= 64`-char `<group>__<tool>` names while keeping reserved `"kernel"` built-ins bare.
3. **Three-timeline `EventStream` & binary safety boundary (`proto::event`)**:
   - `EventStream` partitions `Event` rows across three strictly disjoint timelines (`Foreground`, `Bot(BotId)`, and `Channel(SourceId)`).
   - `BlobData { mime, name, bytes: Bytes }` provides `O(1)` reference-counted binary slicing and intentionally omits `serde::Serialize` and `serde::Deserialize` so binary assets cannot be accidentally JSON-encoded as byte integer arrays.
4. **Deterministic cross-language JSON wire, extension manifest, & identity contracts (`proto::wire`, `proto::extension`, `proto::hook`, `proto::observe`, `proto::identity`)**:
   - Tagged enums (`EventStream`, `Part`, `EventKind`, `DataClientFrame`, `StreamFrame`, `DataServerFrame`, `ExtensionClientFrame`, `ExtensionServerFrame`) use flat internal tagging `#[serde(tag = "type", rename_all = "snake_case")]` over struct/map payloads (`DataClientFrame::Send` carries `{ idempotency_key, parts, priority, meta }` with `Priority::High` default so `Source` identity and `meta["label"]` stay server-authoritative on `DataSession`; `ExtensionClientFrame::Register` carries `ExtensionRegistration { protocol_version, source, capability_groups, hooks, observe, control_namespaces }`).
   - `proto::identity` defines canonical `PlaneAccess { data, control, extension }` (`Display`, `#[serde(deny_unknown_fields)]`), `UpcallAccess`, `SyscallAccess`, `ExtensionPermissions`, shared `CreatePairingRequest`, and pure serializable KERI-inspired identity and pairing contracts (`IdentityLog`, `KeyEvent`, `IdentityProfile`, `SignedIdentityProfile`, `FieldPatch<T>`, `IdentityProfilePatch`, `IdentityChallengeProof`, `IdentitySnapshot`, `PairingTicket`, `PairingTicketSummary`, `PairingRedeemRequest`, `PairingRedeemResponse`) with secret redaction in `Debug` and compact lossless binary `om://p/<base64url>` URI encoding.
   - `proto::extension` defines declarative `ExtensionManifest` (`extension.toml` Schema v1), validation, 1:1 `to_permissions()` mapping, and `ext.*` runtime DTOs (`ExtensionRuntimeState`, `ExtensionSummary`, `ExtensionDetail`, `ExtensionInstallResult`, `ExtensionRemoveResult`).
5. **Strict intra-crate DAG and workspace lints**:
   - Module dependency order inside `crates/proto` is strictly acyclic (`id` <- `identity` & `capability` <- `event` <- `wire`).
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
- Domain ID, identity/pairing, capability group, hook, observe, extension manifest, three-timeline event, and three-plane wire contracts: [crates/proto/src/lib.rs](../../crates/proto/src/lib.rs), [crates/proto/src/id.rs](../../crates/proto/src/id.rs), [crates/proto/src/identity.rs](../../crates/proto/src/identity.rs), [crates/proto/src/capability.rs](../../crates/proto/src/capability.rs), [crates/proto/src/hook.rs](../../crates/proto/src/hook.rs), [crates/proto/src/observe.rs](../../crates/proto/src/observe.rs), [crates/proto/src/extension.rs](../../crates/proto/src/extension.rs), [crates/proto/src/event.rs](../../crates/proto/src/event.rs), [crates/proto/src/wire.rs](../../crates/proto/src/wire.rs)
- Modular golden JSON wire contract and zero-copy invariant suite: [crates/proto/tests/unit/main.rs](../../crates/proto/tests/unit/main.rs), [crates/proto/tests/unit/id.rs](../../crates/proto/tests/unit/id.rs), [crates/proto/tests/unit/identity.rs](../../crates/proto/tests/unit/identity.rs), [crates/proto/tests/unit/capability.rs](../../crates/proto/tests/unit/capability.rs), [crates/proto/tests/unit/extension.rs](../../crates/proto/tests/unit/extension.rs), [crates/proto/tests/unit/event.rs](../../crates/proto/tests/unit/event.rs), [crates/proto/tests/unit/wire.rs](../../crates/proto/tests/unit/wire.rs)
- Automated Rust + governance CI workflow: [.github/workflows/ci.yml](../../.github/workflows/ci.yml)
