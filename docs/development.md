# Development

English is the working language of this repository. This document covers contributor setup, daily workflow, and provenance discipline. Commands live in the root [AGENTS.md](../AGENTS.md); durable decision rationale lives in [docs/decisions/](../docs/decisions/).

## Prerequisites

- Git
- Node.js >= 18 (deterministic governance gates in `scripts/`)
- Rust >= 1.98 (`edition = "2024"`, `cargo fmt`, `cargo clippy`)
- PostgreSQL 16+ (optional; required only when running `crates/storage` `postgres` backend integration suites)

## Daily workflow

1. Work directly on a clean mainline or short-lived branch per [CONTRIBUTING.md](../CONTRIBUTING.md), keeping a single canonical implementation path with zero legacy compatibility shims.
2. Make a focused change; update any affected spec, durable decision, documentation, and behavior evidence in the same change.
3. Run the repository governance gates:
   ```sh
   node scripts/run-gates.mjs
   ```
4. Run the Rust formatting, lint, and test suites:
   ```sh
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets --all-features -- -D warnings
   cargo test --workspace --all-features
   ```
5. Commit verified progress promptly in small, atomic commits with a message that states the *why* (including a decision record reference when applicable) so work is never lost in uncommitted local state.

## Naming and contract alignment

Every crate, test, specification, and architecture document in this repository shares a single, unambiguous vocabulary:

1. **One canonical term per domain concept**: Use the exact domain nouns established in [docs/architecture.md](architecture.md) (`Actor`, `Event`, `EventStream`, `EventPage`, `EventAppendRole`, `EventAppendRequest`, `EventAppendReceipt`, `Timeline`, `Part`, `BlobData`, `BlobWriter`, `Source`, `MachineId`, `ExtensionId`, `UtcDateTime`, `PlaneAccess`, `UpcallKind`, `SyscallScope`, `ExtensionPermissions`, `ExtensionManifest`, `ExtensionManagement`, `ExtensionSupervisor`, `ExtensionConfigSchema`, `ConfigFieldSpec`, `ConfigFieldType`, `ConfigReloadMode`, `ConfigSuggestionSource`, `ConfigCondition`, `ExtensionConfigView`, `ExtensionConfigPatchRequest`, `ExtensionConfigPatchResult`, `ExtensionConfigTestRequest`, `ExtensionConfigTestResult`, `ExtensionConfigSnapshot`, `ConfigApplyAction`, `LiveExtensionConfig`, `ExtensionConfigStore`, `ExtensionInstallSource`, `ExtensionRegistryIndex`, `RegistryExtensionEntry`, `RegistryArtifact`, `RegistryClient`, `ExtensionHost`, `ExternalExtensionEntry`, `ExtensionSession`, `ExtensionConnection`, `ResilientExtensionConnection`, `SignalConnection`, `SignalStreamEvent`, `ResilientSignalConnection`, `SignalsApi`, `ExtensionClient`, `ExtensionClientConfig`, `ExtensionHandler`, `ExtensionCallContext`, `ExtensionSignalContext`, `ExtensionHandlerError`, `ExtensionRuntimeEnv`, `ExtensionCliTarget`, `IdentityLog`, `IdentityProfile`, `SignedIdentityProfile`, `IdentitySignRequest`, `IdentitySignature`, `PairingTicket`, `CreatePairingRequest`, `PairingPolicy`, `PairOptions`, `TokenSummary`, `CreateTokenRequest`, `CreatedToken`, `RotateTokenRequest`, `RotatedToken`, `TokenRevocationReason`, `IdentityUpdateHook`, `IpNet`, `RateLimitConfig`, `RateLimiter`, `RateLimitSection`, `Capability`, `CapabilityOutput`, `ObservedCall`, `CapabilityGroup`, `CapabilityGroupSummary`, `CapabilityTemplateLink`, `GroupClaim`, `GroupInstructions`, `AgentExposure`, `ControlActionSpec`, `ControlServiceSpec`, `ControlServiceSummary`, `ControlCallMeta`, `PolicyRule`, `CapabilitySelector`, `HookSelector`, `SlotSelector`, `SkillSelector`, `SkillFile`, `SkillFrontmatter`, `ResolvedSkillMetadata`, `SkillRecord`, `SkillSummary`, `SkillListResponse`, `SkillPutFile`, `SkillPutRequest`, `RemoteSkillSpec`, `SkillRegistry`, `SkillsApi`, `LocalSkillFile`, `SkillPutTreeOutcome`, `SkillSyncer`, `SkillSyncSnapshot`, `Resource`, `Hook`, `HookPoint`, `HookMeta`, `HookContext`, `HookRegistry`, `SignalBus`, `Signal`, `CustomSignal`, `SignalChannel`, `SignalTopic`, `SignalFilter`, `SignalSpec`, `SignalSummary`, `SignalEmitRequest`, `SignalEmitReceipt`, `SignalSubscription`, `SignalSession`, `SignalCatalog`, `SignalRecv`, `SignalDispatcher`, `UpcallDispatcher`, `RuntimeChangeKind`, `SecretStore`, `FsSecretStore`, `Bot`, `BotRecord`, `BotPolicy`, `BotPolicyLayer`, `BotPolicyPatch`, `BotPatch`, `BotPool`, `BotSender`, `BotSpawnRequest`, `BotTalkRequest`, `BotTalkReceipt`, `BotStore`, `Context`, `StaticSlot`, `Oracle`, `OracleHost`, `OracleApi`, `OracleBaseline`, `ReasoningEffort`, `ModelSnapshot`, `RecoveryClass`, `RetryPolicy`, `MediaPolicy`, `RequestMediaPlan`, `CompiledMediaCache`, `StreamErrorPayload`, `CandidateSchedule`, `GenerateRequest`, `ProbeReport`, `RuntimeMetrics`, `UsageRecord`, `TelemetryPruneReport`, `Envelope`, `PriorityInbox`, `Gateway`, `ControlContext`, `ControlNamespace`, `GatewayServer`, `OMachineClient`, `StatusSnapshot`, `CapabilitySnapshot`, `BlobSweepReport`, `EndpointPool`, `WireCodec`, `HostError`, `McpManager`, `GatewayMcpHostPort`, `SecretVaultStore`, `McpServerSpec`, `McpSkillSummary`, `McpSkillMountStatus`, `McpSecretVault`, `McpEnvSnapshot`, `McpControlClient`, `WorkspaceManager`, `WorkspaceConfig`, `WorkspaceControlClient`, `WorkspaceDir`, `OutputSpool`, `MemoryManager`, `MemoryRuntimeConfig`, `MemoryControlClient`, `SqliteBackend`, `BankAclResolver`, `RecallEngine`, `WarmObserver`, `Dreamer`, `BrowserManager`, `BrowserConfig`, `BrowserLayout`, `BrowserControlClient`, `BrowserCredentialVault`, `BrowserMasterKey`, `SchedulerManager`, `SchedulerRuntimeConfig`, `SchedulerControlClient`, `SchedulerStore`, `SqliteSchedulerStore`, `TodoManager`, `TodoRuntimeConfig`, `TodoControlClient`, `TodoStore`, `SqliteTodoStore`, `RealtimeManager`, `RealtimeManagerInit`, `RealtimeRuntimeConfig`, `RealtimeControlClient`, `RealtimeProvider`, `RealtimeStateBackend`, `RealtimeClock`, `SystemRealtimeClock`, `RealtimeSignalSink`, `RealtimeSessionRecord`, `RealtimeJoinOffer`, `RealtimeFloorLease`, `RealtimeRoomMetadataEnvelope`, `RealtimeControlEnvelope`, `RealtimeLossyEnvelope`, `EmbodiedManager`, `EmbodiedRuntimeConfig`, `EmbodiedControlClient`, `EmbodiedLayout`, `EmbodiedVault`, `EmbodiedMasterKey`, `DaemonConfig`, `ServerLayout`, `BackupManifest`, `DoctorReport`, `ClientLayout`, `MachineStore`, `MachineProfile`, `StoredToken`, `ConnectionTarget`, `StreamRenderer`, `StreamOutput`, `SecretEnvOverlay`, `InitFlow`, `Keystore`, `LogGuard`, `StartupPairing`, `StartupPairingPolicy`, `ServerDaemon`, `Kernel`, `CancelToken`, `Heartbeat`). Never introduce competing synonyms or ad-hoc aliases for an existing concept.
2. **Semantic, symmetrical identifiers**:
   - Name modules, functions, and variables by their concrete domain responsibility and effect (for example, `run_turn` and `execute_batch` rather than generic `runner`; `pin_event_blobs` rather than `prepare`; `handle_data_frame` rather than `handle_client_frame`; `route_aliases` rather than `route_names`).
   - Keep parallel concepts symmetrical across planes and subsystems (`DataSession` / `SignalSession` / `ExtensionSession` on the server and `DataConnection` / `SignalConnection` / `ExtensionConnection` + `ResilientDataConnection` / `ResilientSignalConnection` / `ResilientExtensionConnection` on the client; `DataClientFrame` / `DataServerFrame`, `SignalClientFrame` / `SignalServerFrame`, and `ExtensionClientFrame` / `ExtensionServerFrame`; `DataEvent::Frame` / `SignalStreamEvent::Frame` / `ExtensionEvent::Frame`; `RemoteCapability` / `RemoteHook` / `RemoteControlNamespace`; `ServerConfig` / `ClientConfig`; `ServerLayout` (`~/.o-machine-server`, binary `oms`) / `ClientLayout` (`~/.o-machine`, binary `om`); `om-ext-<id>` extension packages shipping `oms-ext-<id>` daemon + `om-<id>` companion CLI via `crates/sdk`; `KernelConfig` / `BotConfig`; `EventStore`, `BotStore`, `StateStore`, `BlobStore`, and `SecretStore`).
   - Keep trait and method parameter orders consistent: place the primary typed input or target first (`Capability::invoke(&self, args: Value, ctx: InvokeContext) -> Result<CapabilityOutput>`, `ExtensionHandler::invoke_capability(&self, group: &str, name: &str, args: Value, ctx: ExtensionCallContext) -> Result<CapabilityOutput, ExtensionHandlerError>`, `Hook::call(&self, input: HookInput, ctx: HookContext) -> Result<HookOutput>`, `ControlNamespace::handle(&self, action: &str, payload: Value, ctx: ControlContext)`), followed by boundary dependencies, `&CancelToken`, and streaming callbacks.
3. **Explicit abbreviation vs full-word boundary**:
   - **Environment variables**: Always use the full `OMACHINE_*` prefix (zero `OM_*` exceptions, enforced deterministically by [scripts/verify-rust-hygiene.mjs](../scripts/verify-rust-hygiene.mjs)), e.g. `OMACHINE_SKILLS_DIR`, `OMACHINE_WORKSPACE_SKILLS_DIR`, `OMACHINE_CLI_DIR`, `OMACHINE_DATA_DIR`, `OMACHINE_DEFAULT_REASONING_EFFORT`, `OMACHINE_BOT_REASONING_EFFORT`, `OMACHINE_EXT_*`.
   - **Terminal binaries, compact protocol/key prefixes, and high-frequency model tool names**: Short forms are permitted only where human typing ergonomics or model token budgets justify them (`om`, `oms`, `om-<id>`, `oms-ext-<id>`, `om://p/`, `om-vk-`, `om-rec-`, `om1_`, `exec`, `proc`).
   - **Rust public types, constants, APIs, fields, and shared validation helpers**: Use full domain words without mixing half-abbreviations within the same layer (for example `CONTROL_STATUS` rather than `CTRL_STATUS`, and uniform `run_*` subcommand handlers inside `apps/cli/src/cli/`). Whenever multiple callers (such as `apps/cli` and `extensions/*`) enforce the same validation or metadata resolution contract, hoist one authoritative helper into `crates/proto` (such as `IGNORED_SKILL_ENTRIES`, `resolve_skill_metadata`, `resolve_extension_control_namespace`, `is_valid_control_interface`, `expose_event_idempotency_key`, and `normalize_bot_labels`) instead of duplicating logic across crates.
4. **Minimal public API surface (`pub(crate)` by default)**: Export `pub` only for canonical domain contracts, configuration structs, and active session handles. Keep internal mechanisms — loop parameter structs, lock managers, RAII guards, handoff state machines, init bundles, and built-in capability implementations — private or `pub(crate)`.
5. **Atomic upstream-downstream co-evolution**: Whenever an upstream type, field, method signature, wire tag, or module name changes, update every downstream crate, test, `docs/specs/` record, `docs/` reference, and external architecture baseline in the **same atomic commit**. Partial renames and drift between design baselines and code are treated as blocking defects.

## Agent-Native model-facing surface

Every prompt, context injection, capability specification, JSON Schema description, tool output, and model-facing diagnostic follows the seven design laws in [`.agents/skills/agent-native-surface/SKILL.md`](../.agents/skills/agent-native-surface/SKILL.md) (enforced in code review by `repo-review` blocking requirement #9). Durable rationale lives in [ADR 0019](decisions/0019-semantic-capability-error-architecture.md), [ADR 0022](decisions/0022-dynamic-capability-linking-and-surface-driven-prompts.md), and [ADR 0023](decisions/0023-agent-native-tool-surface-and-output-projections.md): keep `Control Plane DTO`s lossless for UI/CLI consumers while projecting compact receipts or raw unescaped text bodies for LLM tools, narrow individual tools inside shared groups with `CapabilitySpec.exposure`, dynamically prune disabled schema variants, reference tools strictly through link-time tokens (`{{group}}`/`{{tool:<raw>}}`/`{{builtin:<name>}}`), and use `proto::time` ISO/RFC 3339 strings rather than raw epoch milliseconds across all model-facing boundaries.

## Dependency selection

Adopt a pragmatic, engineering-driven dependency policy across all workspace crates:

1. **Prefer modern, actively maintained crates when they materially improve robustness, correctness, or performance**: Do not hand-roll complex protocols, cryptography, TLS/HTTP stacks, parsers, or codecs merely for ideological minimalism. When adding a dependency, pick the latest stable, well-maintained generation (e.g. `reqwest` 0.13 with `rustls` + `system-proxy`, `base64` 0.23, `httpdate` 1) and pin shared versions in `[workspace.dependencies]`.
2. **Avoid gratuitous wrappers and dead weight**: Conversely, keep tight, hot-path, or domain-specific state machines in-house when an external crate would add heavy transitive bloat, rigid abstractions, or weaker control over cancellation and determinism (such as `crates/kernel`'s pure core or `crates/oracle`'s `CancelToken`-aware SSE decoder).
3. **Keep `crates/proto` and `crates/kernel` infrastructure-free**: Heavy transport, database, and vendor HTTP dependencies belong in adapter crates (`crates/storage`, `crates/oracle`, `crates/gateway`, `extensions/*`, `apps/*`), never inside `crates/proto` or `crates/kernel`.

## Process environment, defaults & host path boundaries

Prevent "change A, B silently misses it" drift across binaries and crates:

1. **Zero implicit `std::env` in library crates (`crates/*`)**: Library crates accept typed config structs or pure lookup closures (`lookup: impl Fn(&str) -> Option<String>`, `McpEnvSnapshot`), never hidden `std::env::var` reads (with `crates/oracle`'s explicit opt-in `discover_providers_from_process_env` as the sole documented exception).
2. **One authoritative `src/env.rs` registry per executable package (`apps/*`, `extensions/*`)**: Every executable package declares all supported environment variable constants, `ENV_SPECS` metadata, `std::env` lookups, and `0600 secrets.env` overlay parsing/upserting (`SecretEnvOverlay`, single-track `0600 secrets.env > ambient Process Env` for provider credentials, `CLI > Process Env > config.toml` for `OMACHINE_*` / `RUST_LOG` operational flags) strictly in `{apps,extensions}/<pkg>/src/env.rs` (deterministically enforced by [scripts/verify-rust-hygiene.mjs](../scripts/verify-rust-hygiene.mjs)). Never repeat raw `"OMACHINE_*"`, `"RUST_LOG"`, `"NO_COLOR"`, or `"HOME"` literals elsewhere in `src/`, and never write plaintext API keys into `config.toml`.
3. **Single source of truth for defaults & paths**: Define config defaults once in `config/schema.rs` (`DEFAULT_BIND`, `DEFAULT_MODEL`, `DEFAULT_LOG_LEVEL`, etc.), keep optional CLI flags as `Option<T>` layered over `Default < config.toml < env < CLI`, and derive every host directory/file path through `ServerLayout` rather than repeating ad-hoc `.join(...)` calls.
4. **Declarative extension configuration vs private extension storage**: Extensions requiring user-facing settings or API keys declare `[config]` / `[[config.fields]]` in `extension.toml` and read lock-free hot-reloaded snapshots via `ctx.config()` (`sdk::LiveExtensionConfig` backed by `ext.config.self` and `ConfigChanged` lifecycle pushes; see [ADR 0012](decisions/0012-declarative-extension-configuration-and-lifecycle.md) and [Spec 0015](specs/0015-declarative-extension-configuration.md)). Host-managed extension config lives exclusively in `StateStore["host:ext_config:<id>"]` and `<data-dir>/secrets/ext.vault`—strictly disjoint from the extension's own `ext:<id>:` `state.*` / `secret.*` (`<id>.vault`) scratchpad—and operators manage it uniformly via `om ext config <id> [show | set | unset | test]`.

## Multi-instance and node-bound extension design

O-Machine separates first-party extensions into two deployment classes based on where their authoritative state lives:

- **Singleton cloud-hub services** (`memory`, `scheduler`, `todo`, `mcp`) maintain a single cloud-authoritative database or registry per `oms` instance and bind one canonical Control Plane namespace (`memory.*`, `scheduler.*`, `todo.*`, `mcp.*`).
- **Multi-instance node-bound extensions** (`workspace`, `browser`, and future machine/environment-bound nodes such as `desktop`, `device`, or `robot`) bind to a specific host filesystem, GPU, browser profile, or local peripheral and MUST run concurrently across distinct `ExtensionId`s (`ext:<id>`, e.g. `ext:workspace` + `ext:workspace-macbook` + `ext:workspace-gpu`) against one `oms` without colliding on capabilities, hooks, signals, or Control Plane namespaces.

Every multi-instance node-bound extension must uphold five invariants:

1. **Derive the Control Plane namespace from `SourceId` and declare protocol `interface`**: Never hardcode a singleton Control Plane namespace constant in the daemon, manager, or handler. Resolve the active namespace via `proto::resolve_extension_control_namespace(&source.id, explicit_override, DEFAULT_<EXT>_CONTROL_NAMESPACE)` so `ext:<id>` defaults to `<id>.*`, optional overrides enforce single-source ownership (`<id>` or `<id>-*`), set `.with_interface("<protocol-family>")` on `ControlServiceSpec` so peer discovery via `ext.list(interface=...)` / `control.list` stays decoupled from instance naming, and ensure `ExtensionHandler::invoke_control` + `control_services()` operate strictly on the configured `Option<String>` namespace.
2. **Expose symmetrical daemon flags**: Support `--control-namespace <NAMESPACE>` (backed by `OMACHINE_<EXT>_CONTROL_NAMESPACE`) for valid `<id>-*` overrides and `--no-control-namespace` (`conflicts_with = "control_namespace"`) for capability-only sidecars deployed without `UpcallKind::Control`.
3. **Parameterize the typed Control Plane client**: Provide a lightweight borrowed `<Name>ControlClient<'a>` handle (`new(&OMachineClient, namespace) -> sdk::Result<Self>` validating `proto::permissions::is_valid_control_namespace`, `default_namespace(&OMachineClient) -> Self`, and `namespace(&self) -> &str`) rather than fixed-namespace methods on `OMachineClient`.
4. **Target namespaces in the companion CLI**: Accept a global `--namespace <NAMESPACE>` flag (backed by `OMACHINE_<EXT>_CONTROL_NAMESPACE`, defaulting to the primary namespace) on `om-<id>` and propagate non-default namespaces into any rendered follow-up command hints (e.g. `om browser --namespace browser-macbook handoff resume <tab_id>`).
5. **Disambiguate injected context and keep Upcalls isolated**: Capabilities (`ext_<id>_<group>__<tool>`) and hooks (`(owner = source_id, hook_id)`) are isolated per `ext:<id>` by the kernel; when a `BeforeInfer` (`Zone 3A`) hook injects runtime state that may coexist across multiple instances (such as open browser tabs), include the non-default namespace in the injected section header so Bots can match identifiers to the right node.

## Diagnostic logging convention

Diagnostic logging (`tracing`) is strictly separated from business telemetry (`kernel::telemetry::Telemetry`) and owned centrally by executable binaries:

1. **Single subscriber & rotation owner**: Only executable hosts (such as [apps/server/src/logging.rs](../apps/server/src/logging.rs)) and the unified SDK's supervised daemon helper ([crates/sdk/src/daemon.rs](../crates/sdk/src/daemon.rs)) configure `tracing-subscriber`, log formatting (`pretty`/`compact`/`json`), `EnvFilter`, and `tracing-appender` rolling file rotation. All other library crates under `crates/` must depend at most on the lightweight `tracing` facade and never install subscribers or perform log file I/O (`crates/proto` stays zero-logging), enforced deterministically by [scripts/verify-rust-hygiene.mjs](../scripts/verify-rust-hygiene.mjs).
2. **Surgical boundary instrumentation**: Emit structured `tracing::{info, warn, error}` events only at meaningful operational boundaries (recovery, pairing redemption, identity mutation, session connect/disconnect/eviction, auth rejection, route/endpoint failover, reconnect backoff, bot spawn/close/failure). Never log inside per-token streaming hot loops.
3. **Symmetrical field names & strict secret redaction**: Reuse canonical structured field keys (`machine_id`, `source_id`, `extension_id`, `epoch`, `call_id`, `namespace`, `action`, `hook_point`, `bot_id`, `session_id`, `ticket_id`, `provider`, `model`, `route`, `endpoint`, `plane`, `codec`, `error`, `latency_ms`) and never log plaintext bearer tokens, API keys, pairing codes, private signing keys, recovery keys, or raw user message bodies. `#[derive(Debug)]` structs with raw secret/token fields are blocked at gate time by [scripts/verify-rust-hygiene.mjs](../scripts/verify-rust-hygiene.mjs).

## Source attribution

When an implementation is materially derived from a paper, article, community post, benchmark, research report, or copied/adapted code, preserve that provenance at the closest stable repository location:

- For a local algorithm, formula, constant, workaround, or behavior, add a nearby `Source:` comment with a descriptive title, a stable URL or DOI, and what the implementation derived from it.
- For a cross-cutting design, link the implementation entry point to the owning decision record and list the external sources in that record's `## Links` section.
- For generated, vendored, copied, or adapted material, retain the source header or metadata and satisfy the applicable copyright, license, and NOTICE requirements; a citation does not replace license compliance.
- For mutable community pages, include the relevant version or section and an access date when it helps future readers recover the cited evidence.

Routine language idioms and standard-library usage do not need citations. A pull request, issue, prompt, or chat transcript may supplement repository provenance but is never its only home because it can become detached from the implementation.

Example:

```text
// Source: "Exponential Backoff and Jitter" — https://aws.amazon.com/blogs/architecture/exponential-backoff-and-jitter/
// Derived: full jitter prevents synchronized retries.
```

## Working tree

Seeded governance files (`AGENTS.md`, `CLAUDE.md`, `docs/`, `scripts/`, `.agents/skills/`, `.github/`, `CONTRIBUTING.md`, `LICENSE`, `SECURITY.md`, `CODE_OF_CONDUCT.md`, `CODEOWNERS`, `.editorconfig`, `.gitattributes`, `.repo-seed/`) are tracked by `.repo-seed/manifest.json`. Hand-edit them only with intent; the manifest records their hash and update mode preserves intentional edits.

## Editing docs

Follow [docs/AGENTS.md](AGENTS.md): one home per fact, tutorials vs references, hygiene checklist.
