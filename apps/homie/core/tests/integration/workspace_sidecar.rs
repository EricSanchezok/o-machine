// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::BTreeSet;
use std::fs;

use o_machine_homie_core::contract::{LocalWorkspaceStatus, WorkspaceConfigureInput};
use o_machine_homie_core::{HomieError, HomieLayout};
use proto::hook::HookPoint;
use proto::permissions::{SyscallScope, UpcallKind};

use crate::TestResult;
use crate::harness::HomieTestRig;

#[tokio::test]
async fn configure_workspace_mints_least_privilege_token_and_reports_missing_binary() -> TestResult
{
    let rig = HomieTestRig::start().await?;
    let (dir, runtime, _rx) = rig.pair_fresh_homie("ws-mac").await?;
    let admin = rig.admin_client()?;

    // Enabling local workspace when `oms-ext-workspace` is absent must:
    // 1. Mint a dedicated least-privilege `ws-homie-ws-mac` extension token on `oms`.
    // 2. Persist that token at strict `0600` under `tokens/ws-mac.workspace.token`.
    // 3. Return honest `HomieError::WorkspaceBinaryMissing` and set state to `Error`.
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
    assert!(ws_token_path.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(&ws_token_path)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Verify server-side token policy enforces exact least-privilege workspace scope.
    let server_tokens = admin.tokens().list().await?;
    let ws_token = server_tokens
        .iter()
        .find(|t| t.policy.source_id.as_str() == "ext:ws-homie-ws-mac")
        .ok_or("expected minted ws-homie-ws-mac token on oms")?;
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
        BTreeSet::from([SyscallScope::Storage, SyscallScope::Skills])
    );
    assert!(!perms.allows_signal_transcript());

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
