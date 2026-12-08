# 0017 — Symmetric Least-Privilege Extension Authorization Across Supervised, Sidecar, Token, and Pairing Paths

## Status

Accepted
Class: architecture

## Context and Problem Statement

[0008](0008-extension-plane-and-hot-plug-architecture.md) introduced the `5 Upcalls × 9 Syscalls` out-of-process extension contract and `ExtensionPermissions`, applied by `ExtensionHost` via `TokenPolicy::extension(manifest.to_permissions())` (`planes = { data: false, control: true, extension: true }`, `source_id = "ext:<id>"`, `extension = Some(perms)`).

However, external deployment paths added earlier and in Wave 2 — `[[extensions.external_tokens]]` / `--extension-token-file`, `om token create --planes extension`, and `om pair create --planes extension` — continued issuing legacy Wave-0 `TokenPolicy::extension_only(source_id)` tokens (`PlaneAccess::EXTENSION_ONLY = { data: false, control: false, extension: true }`, `extension = None`). This produced a two-way authorization asymmetry:

1. **Overly permissive on Extension Plane & Blob Plane**: Because `authorize_registration`, live `SignalSubscribe`, and `authorize_blob` interpreted `policy.extension == None` as a trusted full operator, an isolated Docker sidecar (such as `oms-browser` executing untrusted web pages) or remote `extension_only` node bypassed Upcall whitelists, `HookPoint` restrictions, `SignalTopic::{Events, Stream}` transcript guards (`TimelineRead`), `control_provide` ownership checks, and `SyscallScope::Storage` blob checks.
2. **Overly restrictive on Control Plane**: Because `planes.control` was `false`, sidecars could not invoke `control_call` (blocking cross-extension composition such as `browser` → `realtime.*`), `signal.emit`, `skills` (forcing `om-ext-workspace` to disable `install_skill`/`delete_skill` in sidecar mode), `bot_control` (`apps/voice`), or isolated `state.*`/`secret.*`/`slot.*`/`inference.generate` syscalls — pushing operators toward either crippled sidecars or over-privileged full operator tokens.

## Decision Drivers

- **100% deployment symmetry**: A local supervised subprocess, an isolated Docker/Kubernetes/systemd sidecar, a directly minted token, and a QR-paired remote node/robot must obey the exact same identity and authorization contract.
- **100% open capabilities under explicit declaration**: Least-privilege security must never cap what an extension can do; any authorized extension/sidecar/node must be able to declare and exercise any combination of the `5 Upcalls × 9 Syscalls`, `hook_points`, `control_provide`, `control_call`, `signal_emit`, and `inference_models`.
- **Single-track pre-1.0 cleanliness**: Eliminate split-brain auth modes, `EXTENSION_ONLY` special cases in `kernel`/`gateway`, and dual-default extension flags rather than layering compatibility shims.
- **Zero self-attestation**: Permissions for external sidecars must always come from operator-controlled `oms` inputs (`manifest_file` or inline `config.toml`, `token.create`, or `pair.create`), never from untrusted sidecar registration frames.

## Considered Options

1. **Delete `EXTENSION_ONLY` / `extension_only` and unify all four extension issuance paths onto `TokenPolicy::extension(ExtensionPermissions)` (`PlaneAccess::EXTENSION = control + extension`)** (Chosen)
2. **Keep `PlaneAccess::EXTENSION_ONLY` (`extension: None`) and hardcode a narrow default Upcall allowlist in `authorize_registration`**
3. **Allow external sidecars to self-report their `extension.toml` during the `WS /v1/extension` handshake**

## Decision Outcome

Chosen option: **Option 1** — eliminate unscoped non-`FULL` Extension Plane tokens and unify supervised `ExtensionHost`, external sidecars (`[[extensions.external]]` / `--external-extension`), `token.create`, and `pair.create` onto `TokenPolicy::extension(ExtensionPermissions)`:

- **Single `PlaneAccess::EXTENSION` & strict `TokenPolicy::validate()`**: `PlaneAccess::EXTENSION_ONLY` is replaced by `PlaneAccess::EXTENSION` (`{ data: false, control: true, extension: true }`). `TokenPolicy::validate()` (and mirrored `PairingPolicy::validate()`) requires `extension: Some(perms)` with `planes == PlaneAccess::EXTENSION` and `source_id == "ext:<id>"` for every non-`FULL` Extension Plane token, while permitting `extension: None` on the Extension Plane strictly for `PlaneAccess::FULL` machine-owner peers. Legacy `planes.extension` Control Plane bypass branches in `crates/kernel` and `crates/gateway` are removed.
- **External Sidecar Parity (`[[extensions.external]]` & `--external-extension`)**: `oms` loads external sidecar permissions from operator-owned `manifest_file` (`extension.toml`, Single Source of Truth) or inline `extension_id` + `[permissions]` (reusing `proto::ExtensionPermissionsSection`), binds `TokenPolicy::extension(perms)` after first-boot `AutoIfNoTokens` pairing evaluation, and blocks colliding local `ExtensionHost` installs for reserved external `ExtensionId`s.
- **Symmetrical Scoped Pairing & CLI**: `CreatePairingRequest`, `PairingPolicy`, `PairingTicketSummary`, and `PairingRedeemResponse` carry `extension: Option<ExtensionPermissions>`; `om token create` and `om pair create` share `--extension-manifest` and full repeatable permission flags covering every `ExtensionPermissions` field.
- **Canonical First-Party Sidecars**: `extensions/workspace` unifies `allow_skill_write = true` across supervised and sidecar modes, and `deploy/` aligns `oms-workspace` and `oms-browser` to `ext:workspace` / `ext:browser` backed by their canonical `extension.toml` manifests.

### Positive Consequences

- **Zero authorization cliff**: Compromised sidecars or remote nodes can never silently install hooks, read conversation transcripts, hijack foreign namespaces, or exfiltrate arbitrary blobs.
- **100% open sidecar composability**: Isolated Docker containers (`workspace`, `browser`, future `realtime`, `voice`, and physical robot nodes) can declare and use any `5 × 9` primitive, `control_call`, and `signal_emit` identically to local extensions.
- **Simpler microkernel**: Removes `EXTENSION_ONLY` special cases from both `crates/kernel` and `crates/gateway` and eliminates dual-default behavior in `extensions/workspace`.

### Negative Consequences

- Operators deploying external sidecars via CLI or Compose must supply the extension's `extension.toml` manifest (or inline `[permissions]` in `config.toml`) alongside the secret token file rather than passing only a bare `<source_id>=<token_file>`.
- Pre-1.0 deployments with legacy `[[extensions.external_tokens]]`, `--extension-token-file`, or persisted `EXTENSION_ONLY` tokens must update to `[[extensions.external]]` / `--external-extension` and re-issue scoped extension tokens.

## Pros and Cons of the Options

### Option 1: Delete `EXTENSION_ONLY` and Unify All Issuance Paths onto `TokenPolicy::extension(ExtensionPermissions)`

- Good, because it closes the Upcall/Signal/Blob privilege leak completely, unlocks 100% of `5 × 9` capabilities for Docker sidecars and remote paired nodes, removes special-case transport branches, and establishes one conceptual model for extensions regardless of deployment topology.
- Bad, because it is a pre-1.0 breaking change to `[[extensions.external_tokens]]`, `--extension-token-file`, and `PlaneAccess::EXTENSION_ONLY` across proto, server, CLI, deploy templates, and tests.

### Option 2: Keep `PlaneAccess::EXTENSION_ONLY` with a Hardcoded Narrow Default Allowlist

- Good, because existing `--extension-token-file` and `om pair create --planes extension` invocations keep working without manifest or permission flags.
- Bad, because it preserves the split-brain model: Docker sidecars still cannot use `skills`, `control_call`, `signal.emit`, or `bot_control` without inventing a second override mechanism, and remote nodes cannot opt into `Hook` or `Signal` cleanly.

### Option 3: Let Sidecars Self-Report `extension.toml` During Handshake

- Good, because `oms` Compose overrides would not need to mount `extension.toml`.
- Bad, because it violates least-privilege security completely: a compromised sidecar container could simply modify its handshake payload to request `timeline_read`, `before_input`, or `secrets`.

## Links

- Related ADR: [0008 — Unified `ExtensionPlane`, `5 Upcalls × 9 Syscalls` contract, and hot-pluggable out-of-process extensions](0008-extension-plane-and-hot-plug-architecture.md)
- Related ADR: [0009 — Standalone `extensions/workspace` execution extension, Cloud Linux Sidecar first, and non-blocking limits](0009-workspace-extension-architecture.md)
- Related ADR: [0011 — Unified `Signal` bus (`Observe` → `Signal`), tri-channel blast-radius isolation, and asynchronous inter-extension Pub/Sub](0011-unified-signal-bus-and-inter-extension-pubsub.md)
- Related ADR: [0016 — Standalone `extensions/browser` sidecar, `PinchTab` HTTP backend behind `BrowserBackend`, zero-plaintext credential injection, and deferred media plane](0016-browser-extension-architecture.md)
- Governing Spec: [0018 — Symmetric Extension Authorization & External Sidecar Parity](../specs/0018-symmetric-extension-authorization.md)
