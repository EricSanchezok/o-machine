# 0012 — Declarative Extension Configuration (`[config]` / `[[config.fields]]`), Isolated `ext.vault` Storage, and `NeedsConfig` Lifecycle

## Status

Accepted
Class: architecture

## Context and Problem Statement

Out-of-process O-Machine extensions (for example, an image-generation extension choosing between OpenAI / Fal / ComfyUI, an external search provider, or a messaging channel bridge) routinely require user-supplied settings and API keys before they can do useful work. Prior to this decision, O-Machine only offered two awkward extremes:

1. **Extension-private custom CLI + ad-hoc `state.*` / `secret.*` RPCs**: Every extension had to author its own companion `om-<id>` CLI flags, input validation, secret masking, and onboarding wizard, while Web / Desktop / Mobile surfaces had no machine-readable schema to render a generic settings form.
2. **Expanding kernel `Oracle` for non-LLM modalities**: Stuffing image generation, TTS, video, or search providers into `crates/oracle` would bloat the minimal text/reasoning microkernel with unbounded vendor churn.

Industry platforms that solve extension configuration well (VS Code `contributes.configuration`, Raycast `preferences`, Dify / OpenClaw plugin manifests) converge on a **manifest-declared configuration schema + host-managed settings/secret storage**. However, naive ports of that pattern carry well-known failure modes:

- **Turing-complete JSON Schema bloat** (`oneOf`, `allOf`, recursive `if/then/else` graphs) produces fragile form renderers and subtle client/server validation drift.
- **Cold-start crash loops** occur when a host spawns a freshly installed extension whose required API key is not yet set, burning crash backoff budgets.
- **Secret leakage & storage coupling** happen if configuration secrets share the extension's general `ext:<id>:` scratchpad (`state.*` / `secret.*`), if full-replace PUT endpoints overwrite unchanged secrets with placeholder strings, or if plaintext secrets ride over WebSocket push notifications.
- **Permission-surface inflation** happens if every host feature adds a new `SyscallScope` or `UpcallKind`, eroding O-Machine's minimal `5 Upcalls × 9 Syscalls` microkernel invariant.

## Decision Drivers

- **Keep `5 Upcalls × 9 Syscalls` completely untouched**: Do not add a new `SyscallScope::Config` or `UpcallKind::Config`; derive self-config identity strictly from the authenticated extension session and reuse existing Control Plane + WS lifecycle seams.
- **Zero-secret exposure on operator views and WS push frames**: Operators inspect redacted presence metadata (`SecretFieldStatus { is_set, updated_at_ms }`); extensions pull decrypted snapshots strictly for themselves over authenticated HTTP Control Plane (`ext.config.self`).
- **80/20 declarative schema with a single source of truth**: One pure validation and 1-level acyclic `visible_when` evaluation engine in `crates/proto` shared across `oms`, `om`, `sdk`, and future GUI surfaces—avoiding JSON Schema Turing-completeness and client/server drift.
- **Strict SSOT storage & vault isolation**: Host-managed extension configuration must live in a physically disjoint storage and vault namespace (`host:ext_config:<id>` + `ext.vault`) unreachable from the extension's own `state.*` / `secret.*` syscalls, mirroring `OracleHost`'s `host:oracle:*` + `oracle.vault` boundary.
- **Graceful `NeedsConfig` lifecycle & staged Delta Patch**: Missing required visible fields hold an extension cleanly in `ExtensionRuntimeState::NeedsConfig` (never spawning or crash-looping) and automatically start or cleanly pause it as fields are patched or unset.
- **Keep `Oracle` strictly LLM-focused**: Modality-specific providers (image, video, audio, search) stay out-of-process as configurable extensions.

## Considered Options

1. **Manifest-declared `[config]` / `[[config.fields]]` (6 value types + 1-level acyclic `visible_when` + advisory `suggestions` / `suggestion_source`), isolated `host:ext_config:<id>` + `ext.vault` persistence, zero new `SyscallScope`/`UpcallKind` (`ext.config.{get,patch,self,test}` + `ExtensionServerFrame::ConfigChanged { revision }` + existing `UpcallKind::Control` `test_action`), `ExtensionRuntimeState::NeedsConfig`, lock-free `sdk::LiveExtensionConfig`, and `om ext config` / `om ext install` wizard** (Chosen)
2. **Add `SyscallScope::Config` and `UpcallKind::Config` to the kernel extension plane**
3. **Store extension config inside each extension's own `ext:<id>:` `state.*` / `secret.*` namespace and broadcast config updates over `SignalBus`**
4. **Adopt full JSON Schema Draft 2020-12 (`oneOf`, `$ref`, arbitrary `if/then`) or fold image/audio/video providers directly into `crates/oracle`**

## Decision Outcome

Chosen option: **Option 1** — keep the microkernel minimal while giving every extension first-class declarative configuration, encrypted secret management, zero-restart hot reload, and zero-code CLI/UI form generation:

1. **Pure Single-Source Schema (`crates/proto/src/extension/config.rs`)**:
   - `extension.toml` supports an optional `[config]` header (`schema_version`, `reload = "hot" | "restart"`, optional `test_action = "<ns>.<action>"` validated against the extension's own `control_provide`) and ordered `[[config.fields]]` array-of-tables (preserving author-defined form order).
   - Six flat value types (`string`, `integer`, `number`, `boolean`, `enum`, `string_list`), `secret = true` restricted to `string` with no static `default` or `suggestions`, open advisory `suggestions` + live host `suggestion_source = "oracle_models" | "extensions"`, and strictly 1-level acyclic `visible_when = { field, equals | in }` referencing a non-secret, non-conditional controller field.
   - Hidden conditional fields do not trigger `missing_required`, are pruned from runtime snapshots, yet preserve their persisted values/secrets across provider switches.
   - `ExtensionConfigPatchRequest { id, set, unset }` uses write-only Delta Patch semantics (omitted keys untouched; `secret` cannot be set to `""`; legacy `unknown_stored_keys` from older extension versions are preserved on upgrade and removable via `unset`), with redacted `Debug` and `Drop` zeroization.
2. **Zero New `SyscallScope`, Zero New `UpcallKind` (`crates/kernel`, `crates/gateway`, `apps/server`)**:
   - **Self-read (`ext.config.self`)**: Allowed by `gateway/control/authorize.rs` for any authenticated extension (`policy.extension.is_some()`), rejecting operator callers and non-empty payloads, deriving the target strictly from `Actor::Extension { id }`.
   - **Hot-reload push (`ExtensionServerFrame::ConfigChanged { revision }`)**: Delivered on the high-priority `WS /v1/extension` session lane (symmetric with `Shutdown`), carrying zero secret values.
   - **Connectivity probe (`ext.config.test`)**: Executed outside `ExtensionHost.op_lock` by delegating to the extension's own `config.test_action` via existing `UpcallKind::Control` (`Gateway::invoke_control_service`), returning `ExtensionConfigTestResult { ok, latency_ms, message, details }`.
3. **Physically Disjoint Host Storage & Vault (`apps/server/src/extensions/config_store.rs`)**:
   - Non-secret values, revision, and secret timestamps persist in `StateStore["host:ext_config:<id>"]`.
   - Encrypted secrets persist in `SecretStore` reserved host namespace `"ext"` (`<data-dir>/secrets/ext.vault`, single atomic JSON entry under key `"config:<id>"`), strictly unreachable by `state.*` (`ext:<id>:*`) and `secret.*` (`<id>.vault`), with compensating secret rollback if `StateStore` persistence fails and atomic cleanup during `ext.remove`.
4. **Clean `NeedsConfig` State Machine & `RuntimeChangeKind::Extensions` (`apps/server`, `crates/proto`)**:
   - `ExtensionRuntimeState::NeedsConfig` prevents spawning enabled extensions when `missing_required` is non-empty (both on install/upgrade/recovery and when `ext.config.patch` switches providers or unsets a required field, gracefully stopping running processes without crash backoff).
   - Once `missing_required` becomes empty, `ExtensionHost` automatically starts the extension (or hot-notifies / restarts running processes per `reload` mode) and publishes `Signal::RuntimeChanged { kind: RuntimeChangeKind::Extensions }` (zero secrets on `SignalBus`).
5. **Lock-Free SDK Sync & First-Class CLI UX (`crates/sdk`, `apps/cli`, `scripts/`)**:
   - `sdk::LiveExtensionConfig` wraps a `tokio::sync::watch` snapshot (`ctx.config()`), driven by a single coalescing `ConfigSyncWorker` that reconciles on every `Registered` (re)connect, coalesces burst `ConfigChanged` frames monotonically, and isolates `ExtensionHandler::on_config_changed` panics.
   - `apps/cli` adds `om ext config <id> [show | set | unset | test]` (supporting typed `KEY=VALUE`, `--secret-stdin`, `--secret-file`, and an interactive `cliclack` wizard with live `visible_when` evaluation and masked password prompts), auto-launches the wizard on interactive TTY `om ext install` when entering `NeedsConfig`, and updates `scripts/build-extension-bundle.mjs` to parse `[[config.fields]]`, floats, and inline tables cleanly.

### Positive Consequences

- **Zero-boilerplate extension configuration**: An extension author declares `[[config.fields]]` in `extension.toml` and reads `ctx.config().str("model")` / `ctx.config().secret("api_key")`—getting CLI forms, masked secrets, encrypted vault storage, hot reload, and future Web/Desktop UI forms automatically.
- **Preserves microkernel discipline**: `5 Upcalls × 9 Syscalls` stays intact, `Oracle` remains focused on LLM inference, and extensions cannot tamper with host-managed config storage.
- **Zero-crash onboarding & zero-secret leakage**: Unconfigured extensions stay cleanly in `NeedsConfig` instead of crash-looping; secrets never touch `ext.config.get`, `SignalBus`, `WS /v1/extension`, logs, or `config.toml`.

### Negative Consequences

- **No arbitrary nested object arrays in declarative `[config]`**: Complex multi-record collections (such as MCP server inventories or workspace mounts) remain better served by dedicated `ControlNamespace` CRUD actions (`mcp.*`, `workspace.*`) rather than cramming tables-of-tables into `[config]`.
- **Upgrades introducing new required fields pause until configured**: If a new extension version adds a visible `required = true` field without a `default`, the upgraded extension cleanly transitions to `NeedsConfig` until the operator provides the new value.

## Pros and Cons of the Options

### Option 1: Declarative `[config]` + `ext.vault` + Zero New Upcalls/Syscalls + `NeedsConfig`

- Good, because it hits the 80/20 sweet spot across CLI and future GUI clients, keeps `5 × 9` unchanged, enforces strict secret isolation, and reuses existing `Control` and `WS /v1/extension` transport paths.
- Bad, because it intentionally excludes arbitrary nested objects and multi-hop conditional expressions (handled by dedicated extension Control RPCs when needed).

### Option 2: New `SyscallScope::Config` and `UpcallKind::Config`

- Good, because config reads and pushes would appear explicitly in the permission matrix.
- Bad, because every extension with `[config]` would be forced to declare redundant boilerplate (`upcalls = ["config"]`, `syscalls = ["config"]`) even though `[config]` in `extension.toml` already declares ownership and an extension can only ever read its own config.

### Option 3: Reuse Extension `ext:<id>:` `state.*`/`secret.*` + Push Over `SignalBus`

- Good, because it requires fewer host storage keys.
- Bad, because buggy extensions could corrupt or overwrite operator-managed config and secrets via their own `state.*`/`secret.*` syscalls, and broadcasting per-extension config triggers on global `SignalBus` couples private session hot-reload to public Pub/Sub channels.

### Option 4: Full JSON Schema 2020-12 or Folding Non-LLM Providers into `Oracle`

- Good, because JSON Schema can express arbitrary nested schemas and folding image/audio models into `Oracle` gives one provider registry.
- Bad, because full JSON Schema forces every client (CLI, Web, Desktop, Mobile) to implement a complex conditional form engine prone to drift, while folding non-LLM modalities into `crates/oracle` violates O-Machine's minimal microkernel boundary.

## Links

- Architecture overview: [Architecture](../architecture.md)
- Owning spec: [0015 — Declarative Extension Configuration System](../specs/0015-declarative-extension-configuration.md)
- Related ADRs: [0008 — Unified `ExtensionPlane`, `5 Upcalls × 9 Syscalls` contract, and hot-pluggable out-of-process extensions](0008-extension-plane-and-hot-plug-architecture.md), [0010 — Per-device channel isolation, dedicated read-only `WS /v1/observe`, and host `OracleHost` overlays](0010-remote-oracle-readonly-observe-and-channel-isolation.md), [0011 — Unified `Signal` bus (`Observe` → `Signal`), tri-channel blast-radius isolation, and asynchronous inter-extension Pub/Sub](0011-unified-signal-bus-and-inter-extension-pubsub.md)
- External design references: [VS Code Contribution Points — `contributes.configuration`](https://code.visualstudio.com/api/references/contribution-points#contributes.configuration), [Raycast Extension Preferences Manifest](https://developers.raycast.com/information/manifest#preference-properties)
