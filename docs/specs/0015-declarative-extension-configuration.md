# Declarative Extension Configuration System (`[config]`, `ext.vault`, `NeedsConfig`, and `om ext config`)

Artifact-Version: 1
Status: Implemented

## Intent

Provide a single-track, manifest-declared configuration and encrypted secret management system for out-of-process O-Machine extensions without expanding the `5 Upcalls × 9 Syscalls` microkernel boundary or bloating `crates/oracle` with non-LLM modalities ([ADR 0012](../decisions/0012-declarative-extension-configuration-and-lifecycle.md)). Extension authors declare typed fields in `extension.toml`, `oms` (`ExtensionHost`) owns validation, encrypted persistence, and lifecycle gating (`NeedsConfig`), `crates/sdk` provides lock-free hot-reloaded config snapshots, and `om ext config` (plus future Web/Desktop/Mobile clients) renders both interactive forms and scriptable automation from the exact same schema.

Non-goals: new `SyscallScope` or `UpcallKind` variants, Turing-complete JSON Schema `if/then`/`$ref` graphs, nested object-array editors (use dedicated `ControlNamespace` RPCs such as `mcp.*`), or putting image/audio/video providers inside `crates/oracle`.

## Contract

1. **Manifest Schema & Pure Evaluation Engine (`crates/proto/src/extension/config.rs`, `mod.rs`)**:
   - `ExtensionManifest` accepts an optional `[config]` section (`ExtensionConfigSchema { schema_version, reload: ConfigReloadMode::{Hot, Restart}, test_action: Option<String>, fields: Vec<ConfigFieldSpec> }`, `MAX_EXT_CONFIG_FIELDS = 64`), using ordered `[[config.fields]]` to preserve form layout.
   - `ConfigFieldSpec` supports six types (`string`, `integer`, `number`, `boolean`, `enum`, `string_list`), `required`, `secret` (`string` only, no `default`, no `suggestions`/`suggestion_source`), `deprecated`, closed `options`, open advisory `suggestions`, dynamic `suggestion_source: ConfigSuggestionSource::{OracleModels, Extensions}`, numeric `min`/`max` (`serde_json::Number`), string `min_len`/`max_len`, list `max_items`, and 1-level acyclic `visible_when: ConfigCondition { field, equals | in }` targeting a non-secret, non-conditional `enum`/`string`/`boolean` field.
   - `ExtensionConfigSchema::validate` enforces key syntax (`snake_case` `1..=64`), uniqueness, constraint/type matching, 1-level acyclicity, and `test_action` ownership inside `permissions.control_provide` + `UpcallKind::Control`.
   - `ExtensionConfigSchema::evaluate` computes visible fields, `effective_values` (defaults applied, hidden fields pruned), ordered `missing_required`, and preserved legacy `unknown_stored_keys`; `validate_patch` validates Delta Patches atomically, rejects `set ∩ unset`, rejects `""` for secret fields, rejects unknown keys on `set`, and permits `unset` on legacy `unknown_stored_keys`; `ConfigFieldSpec::parse_cli_value` parses typed CLI inputs.
   - `ExtensionRuntimeState` adds `NeedsConfig`; `ExtensionSummary` adds `config_revision: u64` and `missing_config: Vec<String>`; `RuntimeChangeKind` adds `Extensions`; `ExtensionServerFrame` adds `ConfigChanged { revision: u64 }`; `ExtensionConfigPatchRequest`, `ValidatedConfigPatch`, and `ExtensionConfigSnapshot` redact secrets in `Debug` and zeroize plaintext secrets on `Drop`.
2. **Kernel Authorization & Session Lifecycle Push (`crates/kernel`)**:
   - `gateway/control/authorize.rs` authorizes `"ext.config.self"` for any authenticated extension (`policy.extension.is_some()`), while keeping `"ext.config.get"`, `"ext.config.patch"`, and `"ext.config.test"` operator-only (`!is_extension`).
   - `Gateway::notify_extension_config_changed(&SourceId, revision)` pushes `ExtensionServerFrame::ConfigChanged { revision }` on the extension session's high-priority WS lane (zero secrets on wire); `Gateway::list_model_ids()` resolves live `OracleModels` suggestions; `Gateway::invoke_control_service(...)` dispatches `test_action` via existing `ControlNamespace` / `UpcallKind::Control`.
3. **Gateway Client & Lock-Free SDK Sync (`crates/gateway`, `crates/sdk`)**:
   - `gateway` maps `ExtensionServerFrame::ConfigChanged` to `ExtensionEvent::ConfigChanged { revision }` and adds `ExtensionsApi::{config_get, config_patch, config_test, self_config}` with zero `kernel` dependency.
   - `sdk::LiveExtensionConfig` (`crates/sdk/src/ext/config.rs`) exposes lock-free `.current()`, `.revision()`, `.subscribe()`, and `.refresh()`, updated monotonically by a coalescing `ConfigSyncWorker` on every `Registered` (re)connect and burst `ConfigChanged` notice, invoking panic-isolated `ExtensionHandler::on_config_changed(&snapshot, ctx)` and surfacing `ctx.config()` on both `ExtensionCallContext` and `ExtensionSignalContext` (silently degrading to revision `0` on bare kernels without `ExtensionHost`).
4. **Host Storage Isolation, `NeedsConfig` Supervision & 4 Control RPCs (`apps/server`)**:
   - `ExtensionConfigStore` (`apps/server/src/extensions/config_store.rs`) persists non-secret values, monotonic `revision`, and secret timestamps in `StateStore["host:ext_config:<id>"]` and encrypted secrets in `SecretStore` reserved host namespace `"ext"` (`<data-dir>/secrets/ext.vault`, 1 atomic JSON entry under `"config:<id>"`), physically disjoint from `ext:<id>:*` and `<id>.vault`, with compensating secret rollback on state write errors and atomic wipe on `ext.remove` (counted in `ExtensionRemoveResult.{wiped_state_keys, wiped_secrets}`).
   - `ExtensionHost` mounts 4 actions on its reserved `"ext"` namespace (`ext.config.get`, `ext.config.patch`, `ext.config.self`, `ext.config.test`), emits `Signal::RuntimeChanged { kind: RuntimeChangeKind::Extensions }` via `Weak<SignalBus>`, executes `ext.config.test` strictly outside `op_lock`, and drives `SupervisorCommand::ConfigReconciled`: enabled extensions with non-empty `missing_required` stay/transition gracefully into `NeedsConfig` (never spawning or burning crash backoff), auto-start upon becoming ready, and apply `HotNotified` or `Restarted` on running processes according to `schema.reload`.
5. **CLI `om ext config`, Auto-Wizard Install & Bundler Compatibility (`apps/cli`, `scripts/`)**:
   - `apps/cli` adds `om ext config <id> [show | set | unset | test]` supporting typed `KEY=VALUE`, `--secret-stdin KEY`, `--secret-file KEY=PATH`, redacted tables, and an interactive `cliclack` wizard (live `visible_when`, masked `•` secrets preserving existing values on empty Enter, advisory dropdowns with custom fallback, and optional post-save `test` probe).
   - `om ext install` auto-launches the wizard on interactive TTY when an installed extension enters `NeedsConfig` (without `--yes`/`--json`/`--disabled`), while non-interactive runs never block `stdin` and print missing field hints; `om ext list` / `inspect` / permission audit cards surface `needs_config` and `[config]` summaries.
   - `scripts/build-extension-bundle.mjs` natively parses `[table.subtable]`, `[[config.fields]]`, floats, and inline tables `{ ... }` with zero external dependencies.

## Plan

1. Implement pure `[config]` schema, validation, evaluation, Delta Patch, and snapshot contracts in `crates/proto/src/extension/config.rs`.
2. Wire `"ext.config.self"` authorization, `ConfigChanged` WS push, `list_model_ids`, and `invoke_control_service` in `crates/kernel`.
3. Add `ExtensionEvent::ConfigChanged` and `ExtensionsApi` config methods in `crates/gateway`, then build `LiveExtensionConfig` + `ConfigSyncWorker` in `crates/sdk`.
4. Implement `ExtensionConfigStore` (`host:ext_config:<id>` + `ext.vault`), `NeedsConfig` supervision, and `ext.config.{get,patch,self,test}` in `apps/server`.
5. Implement `om ext config`, interactive install guidance, UI summaries in `apps/cli`, and TOML upgrades in `scripts/build-extension-bundle.mjs`; align ADR 0012, specs, and living docs.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo clippy -p proto --no-default-features --all-targets -- -D warnings`
- `cargo clippy -p gateway --no-default-features --all-targets -- -D warnings`
- `cargo clippy -p gateway --no-default-features --features server --all-targets -- -D warnings`
- `cargo clippy -p gateway --no-default-features --features client --all-targets -- -D warnings`
- `cargo clippy -p om-ext-mcp --no-default-features --features client --all-targets -- -D warnings`
- `cargo clippy -p om-ext-mcp --no-default-features --features host --all-targets -- -D warnings`
- `cargo clippy -p om-ext-workspace --no-default-features --features client --all-targets -- -D warnings`
- `cargo clippy -p om-ext-workspace --no-default-features --features host --all-targets -- -D warnings`
- `cargo test --workspace --all-features`
- `node scripts/run-gates.mjs`

## Evidence

- Proto contracts, validators, 1-level `visible_when` engine, wire frames, & unit suites: [crates/proto/src/extension/config.rs](../../crates/proto/src/extension/config.rs), [crates/proto/src/extension/mod.rs](../../crates/proto/src/extension/mod.rs), [crates/proto/src/signal.rs](../../crates/proto/src/signal.rs), [crates/proto/src/wire.rs](../../crates/proto/src/wire.rs), [crates/proto/tests/unit/extension.rs](../../crates/proto/tests/unit/extension.rs), [crates/proto/tests/unit/wire.rs](../../crates/proto/tests/unit/wire.rs)
- Kernel authorization, `ConfigChanged` WS push, `invoke_control_service`, & integration test: [crates/kernel/src/gateway/control/authorize.rs](../../crates/kernel/src/gateway/control/authorize.rs), [crates/kernel/src/gateway/extension/mod.rs](../../crates/kernel/src/gateway/extension/mod.rs), [crates/kernel/src/gateway/mod.rs](../../crates/kernel/src/gateway/mod.rs), [crates/kernel/tests/integration/gateway.rs](../../crates/kernel/tests/integration/gateway.rs)
- Gateway client endpoints/events & SDK lock-free `LiveExtensionConfig` / `ConfigSyncWorker`: [crates/gateway/src/client/extension.rs](../../crates/gateway/src/client/extension.rs), [crates/gateway/src/client/api/extensions.rs](../../crates/gateway/src/client/api/extensions.rs), [crates/gateway/tests/integration/extension_plane.rs](../../crates/gateway/tests/integration/extension_plane.rs), [crates/sdk/src/ext/config.rs](../../crates/sdk/src/ext/config.rs), [crates/sdk/src/ext/mod.rs](../../crates/sdk/src/ext/mod.rs), [crates/sdk/src/ext/context.rs](../../crates/sdk/src/ext/context.rs), [crates/sdk/tests/integration/extension_client.rs](../../crates/sdk/tests/integration/extension_client.rs)
- Server `ExtensionConfigStore` (`ext.vault`), `NeedsConfig` supervisor, `ExtensionHost` RPCs, & E2E lifecycle test: [apps/server/src/extensions/config_store.rs](../../apps/server/src/extensions/config_store.rs), [apps/server/src/extensions/supervisor.rs](../../apps/server/src/extensions/supervisor.rs), [apps/server/src/extensions/mod.rs](../../apps/server/src/extensions/mod.rs), [apps/server/src/runtime.rs](../../apps/server/src/runtime.rs), [apps/server/tests/integration/extension_host.rs](../../apps/server/tests/integration/extension_host.rs)
- CLI `om ext config` / wizard / UI summaries, E2E test, & zero-dep TOML bundler: [apps/cli/src/cli/ext_config.rs](../../apps/cli/src/cli/ext_config.rs), [apps/cli/src/cli/ext.rs](../../apps/cli/src/cli/ext.rs), [apps/cli/src/cli/ui/runtime.rs](../../apps/cli/src/cli/ui/runtime.rs), [apps/cli/tests/integration/ext_cli.rs](../../apps/cli/tests/integration/ext_cli.rs), [scripts/build-extension-bundle.mjs](../../scripts/build-extension-bundle.mjs)
