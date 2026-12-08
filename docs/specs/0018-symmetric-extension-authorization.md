# Symmetric Extension Authorization & External Sidecar Parity

Artifact-Version: 1
Status: Implemented

## Intent

Eliminate the two-way authorization asymmetry between `ExtensionHost`-supervised local extensions and externally connected sidecars / remote extension nodes (`[[extensions.external_tokens]]`, `--extension-token-file`, `om token create --planes extension`, and `om pair create --planes extension`).

Previously, legacy `PlaneAccess::EXTENSION_ONLY` (`{ data: false, control: false, extension: true }`) paired with `TokenPolicy.extension = None` simultaneously:
- left Extension Plane Upcall registration, live `SignalSubscribe`, and `BlobStore` access unguarded against untrusted sidecars/nodes (treating `extension: None` like a trusted full operator), and
- blocked sidecars from calling any Control Plane Syscall (`skills`, `bot_control`, `storage`, `secrets`, `state.*`, `slot.*`, `inference.generate`), `control_call`, or `signal.emit`.

This spec establishes one single-track, 100% open, least-privilege authorization contract — `TokenPolicy::extension(ExtensionPermissions)` — across every extension deployment topology (local subprocess, isolated Docker/K8s/systemd sidecar, direct token creation, and single-use QR/URI pairing).

Non-goals: host-managed `ext.config.*` lifecycle for external Docker sidecars (container orchestration owns sidecar runtime configuration), or implementing the future `realtime` media extension.

## Contract

1. **Unified `PlaneAccess::EXTENSION` & Single-Source `TokenPolicy::validate()` (`crates/proto`, `crates/kernel`, `crates/gateway`)**:
   - Delete `PlaneAccess::EXTENSION_ONLY`, `TokenPolicy::extension_only`, `CreatePairingRequest::extension_only`, and `PairingPolicy::extension_only`.
   - Define `PlaneAccess::EXTENSION = PlaneAccess { data: false, control: true, extension: true }`.
   - `TokenPolicy::extension(perms)` binds `source_id = perms.extension_id.source_id()` (`"ext:<id>"`), `planes = PlaneAccess::EXTENSION`, and `extension = Some(perms)`.
   - `TokenPolicy::validate()` enforces globally (across `set_memory_token`, `put_token`, `create_token`, `reload_from_state`, and defense-in-depth `authenticate_extension_registration`):
     - `!planes.is_empty()`.
     - When `extension` is `Some(perms)`: `planes == PlaneAccess::EXTENSION`, `source_id == perms.extension_id.source_id()`, and `perms.validate()` passes.
     - When `extension` is `None` and `planes.extension == true`: `planes == PlaneAccess::FULL` (only machine-owner full peers may attach unscoped extensions; zero unscoped non-full Extension Plane tokens may exist).
   - Remove the legacy `planes.extension && is_public_readonly_control_op` / `!planes.control && !planes.extension` special cases in `crates/kernel/src/gateway/mod.rs` and `crates/gateway/src/server/control.rs`; all Control Plane calls strictly require `planes.control == true`, with scoped extensions governed uniformly by `authorize_control_op`.
2. **Symmetrical Scoped Extension Pairing (`crates/proto`, `crates/kernel`)**:
   - `CreatePairingRequest`, `PairingPolicy`, `PairingTicketSummary`, and `PairingRedeemResponse` carry `#[serde(default, skip_serializing_if = "Option::is_none")] pub extension: Option<ExtensionPermissions>`.
   - `CreatePairingRequest::extension(perms)` and `PairingPolicy::extension(perms)` pin `source_id = Some("ext:<id>")` and `planes = PlaneAccess::EXTENSION`.
   - `PairingPolicy::validate()` mirrors `TokenPolicy::validate()`; `redeem_pairing_ticket` issues `TokenPolicy` preserving `extension`.
   - Monotonic privilege attenuation (`caller.policy.planes.contains(requested)`) ensures `FULL` peers can mint/pair `PlaneAccess::EXTENSION` tokens while `CONTROL_ONLY` callers cannot escalate into the Extension Plane.
3. **Manifest-Backed & Inline External Sidecars (`crates/host`, `apps/server`, `deploy/`)**:
   - `crates/host::extension` exposes `load_extension_manifest_from_file` and `load_extension_manifest_with_sha256_from_file`.
   - `apps/server` replaces `[[extensions.external_tokens]]` / `--extension-token-file <source_id>=<path>` with `[[extensions.external]]` (`ExternalExtensionEntry`) and `--external-extension <manifest_path>=<token_path>`:
     - Each entry specifies `token_file`, optional `label`, and **strictly one** of `manifest_file = "<extension.toml>"` OR (`extension_id = "<id>"` + optional inline `permissions: ExtensionPermissionsSection` defaulting to deny-all minimal).
     - Startup validates manifests, inline permissions, duplicate resolved `ExtensionId`s, and secret file permissions **before** initializing `identity/`, registers `TokenPolicy::extension(perms)` strictly **after** `maybe_mint_startup_pairing` so first-boot QR onboarding stays undisturbed, and rejects local `ext.install` / `recover` collisions against reserved external `ExtensionId`s.
     - `oms doctor` (`external_extensions` check) validates both secret file modes and manifests/permissions + duplicate IDs.
   - `deploy/` Dockerfiles and Compose presets align sidecars to `ext:workspace` / `ext:browser`, mount `extension.toml` read-only into `oms` (`OMS_WORKSPACE_MANIFEST_FILE` / `OMS_BROWSER_MANIFEST_FILE` overrides), and pass `--external-extension`.
4. **Symmetrical CLI Token & Pairing Issuance (`apps/cli`)**:
   - `om token create` and `om pair create` share `ExtensionPermissionArgs` supporting either `--extension-manifest <extension.toml>` or `--extension-id <id>` plus repeatable `--upcall`, `--syscall`, `--hook-point`, `--control-provide`, `--control-call`, `--signal-emit`, and `--inference-model` (100% of `ExtensionPermissions`).
   - `om token list`, `om token create`, `om pair list`, and `om pair create` render extension scope metadata cleanly.
5. **Unified First-Party Sidecar Behavior (`extensions/workspace`, `extensions/browser`)**:
   - `oms-ext-workspace` defaults `allow_skill_write` to `true` uniformly across supervised and standalone/sidecar modes (preserving `--allow-skill-write=false` / `OMACHINE_WORKSPACE_ALLOW_SKILL_WRITE=false` for read-only workspace sidecars).
   - Both `extensions/workspace` and `extensions/browser` tests exercise `TokenPolicy::extension(perms)` exclusively.

## Plan

1. Update `crates/proto` (`PlaneAccess::EXTENSION`, `TokenPolicy::validate()`, pairing `extension` field) and `crates/host` (`load_extension_manifest_from_file`).
2. Update `crates/kernel` and `crates/gateway` auth, pairing, and transport enforcement + unit/integration tests.
3. Migrate `apps/server` (`[[extensions.external]]`, `--external-extension`, `ExtensionHost` collision guard, `oms doctor`).
4. Add symmetrical `ExtensionPermissionArgs` + UI output to `apps/cli` (`om token create`, `om pair create`).
5. Align `extensions/workspace`, `extensions/browser`, `deploy/` presets, and repository docs/specs/ADR 0017.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- Feature-isolated clippy on `gateway`, `om-ext-workspace`, and `om-ext-browser`
- `cargo test --workspace --all-features` and `cargo test --doc --workspace --all-features`
- `node scripts/run-gates.mjs`
- Zero stale occurrences of `EXTENSION_ONLY`, `extension_only`, `external_tokens`, or `--extension-token-file` across active contracts, code, deploy manifests, and live docs.

## Evidence

- `proto` & `host` single-source contracts (`PlaneAccess::EXTENSION`, `TokenPolicy::validate()`, `CreateTokenRequest::extension`, scoped `CreatePairingRequest`/`PairingTicketSummary`/`PairingRedeemResponse`, `load_extension_manifest_from_file`): [crates/proto/src/permissions.rs](../../crates/proto/src/permissions.rs), [crates/proto/src/pairing.rs](../../crates/proto/src/pairing.rs), [crates/proto/tests/unit/policy.rs](../../crates/proto/tests/unit/policy.rs), [crates/proto/tests/unit/identity.rs](../../crates/proto/tests/unit/identity.rs), [crates/host/src/extension.rs](../../crates/host/src/extension.rs)
- `kernel` & `gateway` symmetric enforcement & scoped pairing round-trips: [crates/kernel/src/gateway/auth.rs](../../crates/kernel/src/gateway/auth.rs), [crates/kernel/src/gateway/pairing.rs](../../crates/kernel/src/gateway/pairing.rs), [crates/kernel/src/gateway/control/auth.rs](../../crates/kernel/src/gateway/control/auth.rs), [crates/kernel/src/gateway/mod.rs](../../crates/kernel/src/gateway/mod.rs), [crates/kernel/src/gateway/extension/mod.rs](../../crates/kernel/src/gateway/extension/mod.rs), [crates/gateway/src/server/control.rs](../../crates/gateway/src/server/control.rs), [crates/gateway/src/client/api/identity.rs](../../crates/gateway/src/client/api/identity.rs), [crates/kernel/tests/integration/gateway.rs](../../crates/kernel/tests/integration/gateway.rs), [crates/gateway/tests/integration/identity_and_pairing.rs](../../crates/gateway/tests/integration/identity_and_pairing.rs)
- `apps/server` `[[extensions.external]]`, `--external-extension`, `ExtensionHost` collision guard & `oms doctor`: [apps/server/src/config/schema.rs](../../apps/server/src/config/schema.rs), [apps/server/src/config/validate.rs](../../apps/server/src/config/validate.rs), [apps/server/src/cli/serve.rs](../../apps/server/src/cli/serve.rs), [apps/server/src/runtime.rs](../../apps/server/src/runtime.rs), [apps/server/src/extensions/mod.rs](../../apps/server/src/extensions/mod.rs), [apps/server/src/cli/ops.rs](../../apps/server/src/cli/ops.rs), [apps/server/tests/integration/ops.rs](../../apps/server/tests/integration/ops.rs)
- `apps/cli` symmetric `ExtensionPermissionArgs` & terminal scope rendering: [apps/cli/src/cli/pair.rs](../../apps/cli/src/cli/pair.rs), [apps/cli/src/cli/token.rs](../../apps/cli/src/cli/token.rs), [apps/cli/src/cli/ui/identity.rs](../../apps/cli/src/cli/ui/identity.rs), [apps/cli/tests/unit/env_and_cli.rs](../../apps/cli/tests/unit/env_and_cli.rs), [apps/cli/tests/integration/cli_end_to_end.rs](../../apps/cli/tests/integration/cli_end_to_end.rs)
- First-party extensions, `deploy/` presets & MADR decision record: [extensions/workspace/src/bin/oms_ext_workspace.rs](../../extensions/workspace/src/bin/oms_ext_workspace.rs), [extensions/browser/tests/integration/harness.rs](../../extensions/browser/tests/integration/harness.rs), [deploy/docker-compose.standard.yml](../../deploy/docker-compose.standard.yml), [deploy/docker-compose.browser.yml](../../deploy/docker-compose.browser.yml), [docs/decisions/0017-symmetric-extension-authorization-and-external-sidecars.md](../decisions/0017-symmetric-extension-authorization-and-external-sidecars.md)
