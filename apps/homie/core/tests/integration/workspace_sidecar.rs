// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::BTreeSet;
use std::fs;

use o_machine_homie_core::contract::{
    HomieEvent, LocalWorkspaceStatus, PairMachineInput, WorkspaceConfigureInput,
};
use o_machine_homie_core::{HomieError, HomieLayout, HomieRuntime};
use proto::hook::HookPoint;
use proto::permissions::{SyscallScope, UpcallKind};
use tempfile::TempDir;

use crate::TestResult;
use crate::harness::{HomieTestRig, wait_for_connected, wait_for_event};

#[tokio::test]
async fn configure_workspace_reports_missing_binary_without_minting_orphan_token() -> TestResult {
    let rig = HomieTestRig::start().await?;
    let (dir, runtime, _rx) = rig.pair_fresh_homie("ws-mac").await?;
    let admin = rig.admin_client()?;

    // Enabling local workspace when `oms-ext-workspace` is absent must fail BEFORE minting
    // an orphaned server token, returning `HomieError::WorkspaceBinaryMissing`.
    let res = runtime
        .configure_workspace(&WorkspaceConfigureInput {
            enabled: true,
            root_dir: None,
        })
        .await;
    assert!(matches!(res, Err(HomieError::WorkspaceBinaryMissing(_))));

    let ws_state = runtime.workspace_snapshot();
    assert_eq!(ws_state.status, LocalWorkspaceStatus::Error);
    assert_eq!(ws_state.extension_id.as_deref(), Some("ws-homie-ws-mac"));
    assert!(ws_state.last_error.is_some());

    let layout = HomieLayout::new(dir.path());
    let ws_token_path = layout.tokens_dir().join("ws-mac.workspace.token");
    assert!(
        !ws_token_path.exists(),
        "missing sidecar binary must not write an orphan workspace token"
    );
    let server_tokens = admin.tokens().list().await?;
    assert!(
        !server_tokens
            .iter()
            .any(|t| t.policy.source_id.as_str() == "ext:ws-homie-ws-mac"),
        "missing sidecar binary must not mint an orphan server token"
    );

    // Disabling transitions cleanly back to Disabled.
    let disabled = runtime
        .configure_workspace(&WorkspaceConfigureInput {
            enabled: false,
            root_dir: None,
        })
        .await?;
    assert!(!disabled.enabled);
    assert_eq!(disabled.status, LocalWorkspaceStatus::Disabled);

    runtime.shutdown().await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn sidecar_mints_least_privilege_token_and_reports_early_exit_diagnostic() -> TestResult {
    use std::os::unix::fs::PermissionsExt as _;

    let rig = HomieTestRig::start().await?;
    let admin = rig.admin_client()?;
    let dir = TempDir::new()?;
    let homie_dir = dir.path().join("homie");
    let fake_bin = dir.path().join("fake-oms-ext-workspace");
    fs::write(
        &fake_bin,
        "#!/bin/sh\necho 'thread panicked: simulated tls provider failure' >&2\necho 'INFO oms-ext-workspace stopped cleanly' >&2\nexit 0\n",
    )?;
    fs::set_permissions(&fake_bin, fs::Permissions::from_mode(0o755))?;

    let runtime = HomieRuntime::with_options(HomieLayout::new(&homie_dir), Some(fake_bin), None);
    let mut rx = runtime.subscribe();
    let uri = rig.mint_pairing_uri().await?;
    let _ = runtime
        .pair_machine(&PairMachineInput {
            pairing_uri: uri,
            machine_name: Some("ws-exit".to_owned()),
            label: None,
            device_label: Some("Homie Sidecar Test".to_owned()),
            allow_insecure_http: false,
        })
        .await?;
    wait_for_connected(&runtime, &mut rx).await?;

    let _ = runtime
        .configure_workspace(&WorkspaceConfigureInput {
            enabled: true,
            root_dir: None,
        })
        .await?;

    // Verify dedicated `0600` workspace token and exact least-privilege server policy.
    let layout = HomieLayout::new(&homie_dir);
    let ws_token_path = layout.tokens_dir().join("ws-exit.workspace.token");
    assert!(ws_token_path.is_file());
    let mode = fs::metadata(&ws_token_path)?.permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);

    let server_tokens = admin.tokens().list().await?;
    let ws_token = server_tokens
        .iter()
        .find(|t| t.policy.source_id.as_str() == "ext:ws-homie-ws-exit")
        .ok_or("expected minted ws-homie-ws-exit token on oms")?;
    let perms = ws_token
        .policy
        .extension
        .as_ref()
        .ok_or("workspace token must be extension-scoped")?;
    assert_eq!(
        perms.upcalls,
        BTreeSet::from([
            UpcallKind::Capability,
            UpcallKind::Hook,
            UpcallKind::Control,
            UpcallKind::Signal,
        ])
    );
    assert_eq!(perms.hook_points, BTreeSet::from([HookPoint::BeforeInfer]));
    assert_eq!(
        perms.syscalls,
        BTreeSet::from([
            SyscallScope::Storage,
            SyscallScope::Skills,
            SyscallScope::CapabilityInvoke,
        ])
    );
    assert!(!perms.allows_signal_transcript());

    // Even though the failing sidecar exits with status 0, Homie's exit watcher must catch the
    // unexpected termination, prefer the panic stderr line over the trailing 'stopped cleanly'
    // line, update workspace_snapshot() to Error, and emit WorkspaceChanged.
    let err_state = {
        let current = runtime.workspace_snapshot();
        if current.status == LocalWorkspaceStatus::Error {
            current
        } else {
            let ev = wait_for_event(&mut rx, "WorkspaceChanged(Error)", |ev| {
                matches!(
                    ev,
                    HomieEvent::WorkspaceChanged(state)
                        if state.status == LocalWorkspaceStatus::Error
                )
            })
            .await?;
            match ev {
                HomieEvent::WorkspaceChanged(state) => state,
                _ => return Err("unexpected event variant".into()),
            }
        }
    };

    let msg = err_state.last_error.as_deref().unwrap_or_default();
    assert!(
        msg.contains("simulated tls provider failure"),
        "expected stderr diagnostic in last_error, got: {msg}"
    );
    assert_eq!(
        runtime.workspace_snapshot().status,
        LocalWorkspaceStatus::Error
    );

    runtime.shutdown().await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn user_selected_workspace_dir_preserves_existing_permissions() -> TestResult {
    use std::os::unix::fs::PermissionsExt as _;

    let rig = HomieTestRig::start().await?;
    let dir = TempDir::new()?;
    let homie_dir = dir.path().join("homie");
    let user_dir = dir.path().join("shared-project");
    fs::create_dir_all(&user_dir)?;
    fs::set_permissions(&user_dir, fs::Permissions::from_mode(0o755))?;

    let fake_bin = dir.path().join("fake-oms-ext-workspace");
    fs::write(&fake_bin, "#!/bin/sh\nsleep 10\n")?;
    fs::set_permissions(&fake_bin, fs::Permissions::from_mode(0o755))?;

    let runtime = HomieRuntime::with_options(HomieLayout::new(&homie_dir), Some(fake_bin), None);
    let mut rx = runtime.subscribe();
    let uri = rig.mint_pairing_uri().await?;
    let _ = runtime
        .pair_machine(&PairMachineInput {
            pairing_uri: uri,
            machine_name: Some("ws-perm".to_owned()),
            label: None,
            device_label: Some("Homie Perm Test".to_owned()),
            allow_insecure_http: false,
        })
        .await?;
    wait_for_connected(&runtime, &mut rx).await?;

    let _ = runtime
        .configure_workspace(&WorkspaceConfigureInput {
            enabled: true,
            root_dir: Some(user_dir.display().to_string()),
        })
        .await?;

    let mode = fs::metadata(&user_dir)?.permissions().mode() & 0o777;
    assert_eq!(
        mode, 0o755,
        "Homie must never chmod 0700 a user-selected workspace directory"
    );

    runtime.shutdown().await;
    Ok(())
}
