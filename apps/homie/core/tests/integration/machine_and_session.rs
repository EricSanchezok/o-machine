// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::fs;

use o_machine_homie_core::contract::{
    ConnectionState, CreatePairingTicketInput, DirectConnectInput, MachineConnectionTransport,
    MachinePlaneAccess, PairMachineInput, PairingAccessPreset, RenameMachineInput,
};
use o_machine_homie_core::{HomieError, HomieLayout, HomieRuntime};
use tempfile::TempDir;

use crate::TestResult;
use crate::harness::{HomieTestRig, TOKEN_ADMIN, wait_for_connected};

#[tokio::test]
async fn pair_via_keri_uri_persists_0600_and_reloads_across_restart() -> TestResult {
    let rig = HomieTestRig::start().await?;
    let (dir, runtime, _rx) = rig.pair_fresh_homie("studio").await?;

    let snap = runtime.machine_snapshot();
    assert_eq!(snap.connection, ConnectionState::Connected);
    assert_eq!(snap.transport, Some(MachineConnectionTransport::DirectHttp));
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
    assert_eq!(removed.transport, None);
    assert!(removed.active_machine.is_none());
    assert!(removed.machines.is_empty());
    assert!(!layout.tokens_dir().join("direct-local.token").exists());

    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn issue_list_and_redeem_pairing_ticket_enforces_single_use() -> TestResult {
    let rig = HomieTestRig::start().await?;
    let (_dir_a, device_a, _rx_a) = rig.pair_fresh_homie("device-a").await?;

    let snap_a = device_a.machine_snapshot();
    assert_eq!(
        snap_a.machines[0].planes,
        MachinePlaneAccess {
            data: true,
            control: true,
            extension: true,
        }
    );

    // Reject invalid TTLs and empty ticket_id locally before touching the server.
    for bad_ttl in [5_u64, 100_000_u64] {
        assert!(matches!(
            device_a
                .create_pairing_ticket(&CreatePairingTicketInput {
                    access_preset: PairingAccessPreset::Full,
                    ttl_secs: Some(bad_ttl),
                    label: None,
                })
                .await,
            Err(HomieError::InvalidArgument(_))
        ));
    }
    assert!(matches!(
        device_a.revoke_pairing_ticket("   ").await,
        Err(HomieError::InvalidArgument(_))
    ));

    // Device A mints a full-access pairing ticket for Device B.
    let issued = device_a
        .create_pairing_ticket(&CreatePairingTicketInput {
            access_preset: PairingAccessPreset::Full,
            ttl_secs: Some(120),
            label: Some("iPhone 16".to_owned()),
        })
        .await?;
    assert!(issued.pairing_uri.starts_with("om://p/"));
    assert!(issued.direct_only.is_none());
    assert!(issued.qr_module_count >= 21);
    assert!(issued.qr_svg_path.starts_with('M'));
    assert_eq!(issued.label.as_deref(), Some("iPhone 16"));
    assert!(issued.expires_at_ms > issued.created_at_ms);

    let pending = device_a.list_pairing_tickets().await?;
    assert!(
        pending.iter().any(|item| {
            item.ticket_id == issued.ticket_id && item.label.as_deref() == Some("iPhone 16")
        }),
        "newly issued pairing ticket must appear in pair.list"
    );

    // Device B redeems Device A's generated URI directly and connects with its own independent token.
    let dir_b = TempDir::new()?;
    let device_b = HomieRuntime::with_options(HomieLayout::new(dir_b.path()), None, None);
    let mut rx_b = device_b.subscribe();
    let _ = device_b
        .pair_machine(&PairMachineInput {
            pairing_uri: issued.pairing_uri.clone(),
            machine_name: Some("device-b".to_owned()),
            label: None,
            device_label: Some("Device B".to_owned()),
            allow_insecure_http: false,
        })
        .await?;
    wait_for_connected(&device_b, &mut rx_b).await?;
    assert_eq!(
        device_b.machine_snapshot().connection,
        ConnectionState::Connected
    );

    // Single-use enforcement: redeemed ticket vanishes from pending list.
    let pending_after_redeem = device_a.list_pairing_tickets().await?;
    assert!(
        !pending_after_redeem
            .iter()
            .any(|item| item.ticket_id == issued.ticket_id),
        "redeemed pairing ticket must no longer be listed"
    );

    device_b.shutdown().await;
    device_a.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn mixed_ticket_offers_a_direct_only_qr_with_the_same_single_use_code() -> TestResult {
    let iroh = format!("iroh://{}", "12".repeat(32));
    let rig = HomieTestRig::with_additional_endpoints(vec![iroh.clone()]).await?;
    let (_dir, runtime, _rx) = rig.pair_fresh_homie("issuer").await?;
    let issued = runtime
        .create_pairing_ticket(&CreatePairingTicketInput::default())
        .await?;
    let mixed = proto::pairing::PairingTicket::from_uri(&issued.pairing_uri)?;
    assert!(mixed.endpoints.contains(&iroh));
    let direct = issued
        .direct_only
        .ok_or("direct QR missing for mixed ticket")?;
    let ticket = proto::pairing::PairingTicket::from_uri(&direct.pairing_uri)?;
    assert_eq!(ticket.endpoints, std::slice::from_ref(&rig.base_url));
    assert_eq!(ticket.machine_id, mixed.machine_id);
    assert_eq!(ticket.expires_at, mixed.expires_at);
    assert!(ticket.code.eq(&mixed.code), "single-use codes must match");
    let qr = o_machine_homie_core::runtime::encode_qr_svg_path(&direct.pairing_uri)?;
    assert_eq!(direct.qr_module_count, qr.module_count);
    assert!(
        direct.qr_svg_path.eq(&qr.svg_path),
        "QR must encode the direct URI"
    );
    assert_eq!(runtime.list_pairing_tickets().await?.len(), 1);
    let _peer = sdk::OMachineClient::pair(&ticket, sdk::PairOptions::default()).await?;
    assert!(runtime.list_pairing_tickets().await?.is_empty());
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn revoke_and_least_privilege_pairing_ticket_enforce_control_plane() -> TestResult {
    let rig = HomieTestRig::start().await?;
    let (_dir_a, device_a, _rx_a) = rig.pair_fresh_homie("device-a").await?;

    // Revocation flow: mint a ticket, revoke it, and confirm redemption fails.
    let revocable = device_a
        .create_pairing_ticket(&CreatePairingTicketInput {
            access_preset: PairingAccessPreset::DataOnly,
            ttl_secs: Some(300),
            label: Some("Temp Tablet".to_owned()),
        })
        .await?;
    assert!(device_a.revoke_pairing_ticket(&revocable.ticket_id).await?);
    assert!(
        !device_a
            .list_pairing_tickets()
            .await?
            .iter()
            .any(|item| item.ticket_id == revocable.ticket_id)
    );
    let dir_revoked = TempDir::new()?;
    let revoked_runtime =
        HomieRuntime::with_options(HomieLayout::new(dir_revoked.path()), None, None);
    assert!(
        revoked_runtime
            .pair_machine(&PairMachineInput {
                pairing_uri: revocable.pairing_uri,
                machine_name: Some("revoked".to_owned()),
                label: None,
                device_label: Some("Revoked".to_owned()),
                allow_insecure_http: false,
            })
            .await
            .is_err(),
        "revoked pairing ticket must be rejected by server"
    );

    // Least-privilege enforcement: a DataOnly device sees `planes.control == false` and cannot manage tickets.
    let data_only_ticket = device_a
        .create_pairing_ticket(&CreatePairingTicketInput {
            access_preset: PairingAccessPreset::DataOnly,
            ttl_secs: Some(300),
            label: Some("Chat Display".to_owned()),
        })
        .await?;
    let dir_c = TempDir::new()?;
    let device_c = HomieRuntime::with_options(HomieLayout::new(dir_c.path()), None, None);
    let mut rx_c = device_c.subscribe();
    let _ = device_c
        .pair_machine(&PairMachineInput {
            pairing_uri: data_only_ticket.pairing_uri,
            machine_name: Some("device-c".to_owned()),
            label: None,
            device_label: Some("Chat Display".to_owned()),
            allow_insecure_http: false,
        })
        .await?;
    wait_for_connected(&device_c, &mut rx_c).await?;
    assert_eq!(
        device_c.machine_snapshot().machines[0].planes,
        MachinePlaneAccess {
            data: true,
            control: false,
            extension: false,
        }
    );
    assert!(matches!(
        device_c
            .create_pairing_ticket(&CreatePairingTicketInput::default())
            .await,
        Err(HomieError::InvalidArgument(_))
    ));
    assert!(matches!(
        device_c.list_pairing_tickets().await,
        Err(HomieError::InvalidArgument(_))
    ));
    assert!(matches!(
        device_c.revoke_pairing_ticket("pt_any").await,
        Err(HomieError::InvalidArgument(_))
    ));

    device_c.shutdown().await;
    device_a.shutdown().await;
    Ok(())
}
