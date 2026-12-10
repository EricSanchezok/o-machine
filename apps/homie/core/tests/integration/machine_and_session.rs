// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::fs;

use o_machine_homie_core::contract::{ConnectionState, DirectConnectInput, RenameMachineInput};
use o_machine_homie_core::{HomieLayout, HomieRuntime};
use tempfile::TempDir;

use crate::TestResult;
use crate::harness::{HomieTestRig, TOKEN_ADMIN, wait_for_connected};

#[tokio::test]
async fn pair_via_keri_uri_persists_0600_and_reloads_across_restart() -> TestResult {
    let rig = HomieTestRig::start().await?;
    let (dir, runtime, _rx) = rig.pair_fresh_homie("studio").await?;

    let snap = runtime.machine_snapshot();
    assert_eq!(snap.connection, ConnectionState::Connected);
    assert_eq!(snap.active_machine.as_deref(), Some("studio"));
    assert_eq!(snap.machines.len(), 1);
    assert_eq!(
        snap.machines[0].display_name.as_deref(),
        Some("Homie Test Server")
    );
    assert!(!snap.machines[0].machine_id.is_empty());

    let layout = HomieLayout::new(dir.path());
    let token_path = layout.tokens_dir().join("studio.token");
    assert!(token_path.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(&token_path)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    runtime.shutdown().await;

    // Boot a brand-new HomieRuntime pointed at the same directory and verify seamless auto-connect.
    let restarted = HomieRuntime::with_options(layout, None, None);
    let mut rx2 = restarted.subscribe();
    restarted.start().await?;
    wait_for_connected(&restarted, &mut rx2).await?;
    assert_eq!(
        restarted.machine_snapshot().active_machine.as_deref(),
        Some("studio")
    );
    restarted.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn direct_connect_reconnect_and_remove_machine_lifecycle() -> TestResult {
    let rig = HomieTestRig::start().await?;
    let dir = TempDir::new()?;
    let layout = HomieLayout::new(dir.path());
    let runtime = HomieRuntime::with_options(layout.clone(), None, None);
    let mut rx = runtime.subscribe();

    let _ = runtime
        .connect_direct(&DirectConnectInput {
            endpoint: rig.base_url.clone(),
            token: TOKEN_ADMIN.to_owned(),
            machine_name: Some("direct-local".to_owned()),
            label: Some("测试主脑".to_owned()),
            allow_insecure_http: false,
        })
        .await?;
    wait_for_connected(&runtime, &mut rx).await?;
    let snap = runtime.machine_snapshot();
    assert_eq!(snap.active_machine.as_deref(), Some("direct-local"));
    assert_eq!(snap.machines[0].label.as_deref(), Some("测试主脑"));

    // Live rename persists and updates MachineSnapshot immediately without disconnecting.
    let renamed = runtime.rename_machine(&RenameMachineInput {
        name: "direct-local".to_owned(),
        label: Some("工作室主机".to_owned()),
    })?;
    assert_eq!(renamed.machines[0].label.as_deref(), Some("工作室主机"));

    // Clearing label falls back cleanly to None.
    let cleared = runtime.rename_machine(&RenameMachineInput {
        name: "direct-local".to_owned(),
        label: Some("   ".to_owned()),
    })?;
    assert_eq!(cleared.machines[0].label, None);

    // Explicit reconnect keeps profile active and re-establishes Connected state.
    let _ = runtime.reconnect_machine()?;
    wait_for_connected(&runtime, &mut rx).await?;

    // Removing the only machine transitions cleanly back to Unpaired and wipes 0600 token file.
    let removed = runtime.remove_machine("direct-local").await?;
    assert_eq!(removed.connection, ConnectionState::Unpaired);
    assert!(removed.active_machine.is_none());
    assert!(removed.machines.is_empty());
    assert!(!layout.tokens_dir().join("direct-local.token").exists());

    runtime.shutdown().await;
    Ok(())
}
