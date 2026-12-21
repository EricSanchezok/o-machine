// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Startup pairing, key delivery, and the live identity of a relay-backed daemon.

use std::fs;
use std::net::TcpListener as StdTcpListener;

use iroh_relay::server::{Access, AccessControl, ClientRequest};
use std::sync::Arc;
use std::time::Duration;

use gateway::{CreatePairingRequest, DoctorStatus, IrohRelayMode, OMachineClient, PairOptions};
use o_machine_server::{
    DaemonConfig, DaemonStartOptions, Keystore, ServerDaemon, ServerError, ServerLayout,
    StartupPairingPolicy,
};
use proto::identity::IdentityProfilePatch;

use super::{DummyOracle, TempDir, durable_config};
use crate::TestResult;

#[derive(Debug)]
struct HoldRelayConnections(tokio::sync::watch::Receiver<bool>);

impl AccessControl for HoldRelayConnections {
    async fn on_connect(&self, _: &ClientRequest) -> Access {
        let _ = self.0.clone().wait_for(|ready| *ready).await;
        Access::Allow
    }
}

async fn spawn_offline_relay_server(
    access: impl AccessControl,
) -> Result<(String, iroh_relay::server::Server), Box<dyn std::error::Error>> {
    use iroh_relay::server::{
        RelayConfig as RelayServerConfig, RelayUrls, Server as RelayServer,
        ServerConfig as RelayHostConfig,
    };

    let relay_listener = StdTcpListener::bind("127.0.0.1:0")?;
    let relay_addr = relay_listener.local_addr()?;
    let relay_url = format!("http://{relay_addr}");
    let mut relay_cfg = RelayServerConfig::from_http_listener(relay_listener)?;
    relay_cfg.access = Arc::new(access);
    relay_cfg.key_cache_capacity = Some(128);
    relay_cfg.relay_urls = Some(RelayUrls::new([relay_url.parse()?])?);
    let mut host_cfg = RelayHostConfig::default();
    host_cfg.relay = Some(relay_cfg);
    let server = RelayServer::spawn(host_cfg).await?;
    Ok((relay_url, server))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn iroh_transport_daemon_lifecycle_pairing_profile_sync_and_doctor() -> TestResult {
    use gateway::ConnectionTransport;

    let (relay_url, _relay_server) =
        spawn_offline_relay_server(iroh_relay::server::AllowAll).await?;
    let tmp = TempDir::new("iroh-lifecycle")?;
    let mut cfg = durable_config();
    cfg.server.iroh.enabled = true;
    cfg.server.iroh.relay_mode = IrohRelayMode::Custom;
    cfg.server.iroh.relay_urls = vec![relay_url.clone()];
    // The client excludes non-loopback plaintext HTTP by policy. The real QR must
    // be redeemable using its Iroh hint without rewriting the ticket or enabling HTTP.
    cfg.server.advertised_endpoints = vec!["http://192.0.2.1:8080".to_owned()];

    // 1. First boot with Iroh enabled mints 0600 `iroh.key` and embeds `iroh://` in startup QR.
    let daemon1 = ServerDaemon::start(DaemonStartOptions {
        data_dir: tmp.0.clone(),
        config: cfg.clone(),
        startup_pairing: StartupPairingPolicy::AutoIfNoTokens,
        oracle_override: Some(Arc::new(DummyOracle)),
    })
    .await?;
    let iroh_uri = daemon1
        .iroh_endpoint_uri()
        .ok_or("expected active iroh_endpoint_uri")?;
    assert!(proto::is_iroh_endpoint(&iroh_uri) && iroh_uri.contains(&relay_url));
    let startup = daemon1
        .startup_pairing()
        .ok_or("expected startup pairing ticket")?;
    assert!(startup.ticket.endpoints.contains(&iroh_uri));
    assert!(!format!("{startup:?}").contains(&startup.uri));

    let paired = OMachineClient::pair_from_uri(
        &startup.uri,
        PairOptions {
            device_label: Some("Iroh Lifecycle Client".to_owned()),
            device_kind: Some("cli".to_owned()),
            iroh_relay_mode: IrohRelayMode::Custom,
            iroh_relay_urls: vec![relay_url.clone()],
            ..PairOptions::default()
        },
    )
    .await?;
    assert_eq!(paired.machine_id, *daemon1.machine_id());
    assert!(matches!(
        paired.client.active_transport(),
        Some(ConnectionTransport::IrohDirect | ConnectionTransport::IrohRelayed)
    ));
    let doctor = paired.client.host().doctor().await?;
    let iroh_check = doctor
        .checks
        .iter()
        .find(|c| c.name == "iroh_transport")
        .ok_or("missing iroh_transport check in live host.doctor")?;
    assert_eq!(iroh_check.status, DoctorStatus::Pass);
    assert!(iroh_check.summary.contains(&iroh_uri));
    let initial_version = paired.identity.profile.profile.version;
    daemon1.shutdown().await?;

    // 2. Restart with Iroh still enabled -> same EndpointId & zero profile version churn.
    let daemon2 = ServerDaemon::start(DaemonStartOptions {
        data_dir: tmp.0.clone(),
        config: cfg.clone(),
        startup_pairing: StartupPairingPolicy::Never,
        oracle_override: Some(Arc::new(DummyOracle)),
    })
    .await?;
    assert_eq!(
        daemon2.iroh_endpoint_uri().as_deref(),
        Some(iroh_uri.as_str())
    );
    let mut re_cfg = gateway::ClientConfig::new(iroh_uri.clone(), paired.token.clone());
    re_cfg.expected_machine_id = Some(daemon2.machine_id().clone());
    re_cfg.iroh_relay_mode = IrohRelayMode::Custom;
    re_cfg.iroh_relay_urls = vec![relay_url];
    let snap2 = OMachineClient::new(re_cfg)?.identity().fetch(false).await?;
    assert_eq!(snap2.profile.profile.version, initial_version);
    daemon2.shutdown().await?;

    // 3. Restart with Iroh disabled -> strips stale `iroh://` and bumps profile version.
    cfg.server.iroh.enabled = false;
    let daemon3 = ServerDaemon::start(DaemonStartOptions {
        data_dir: tmp.0.clone(),
        config: cfg,
        startup_pairing: StartupPairingPolicy::Never,
        oracle_override: Some(Arc::new(DummyOracle)),
    })
    .await?;
    assert!(daemon3.iroh_endpoint_uri().is_none());
    let snap3 = OMachineClient::new(gateway::ClientConfig::new(
        daemon3.local_http_url(),
        paired.token,
    ))?
    .identity()
    .fetch(false)
    .await?;
    assert_eq!(snap3.profile.profile.version, initial_version + 1);
    assert!(
        snap3
            .profile
            .profile
            .endpoints
            .iter()
            .all(|ep| !proto::is_iroh_endpoint(ep))
    );
    daemon3.shutdown().await?;
    Ok(())
}

fn boot_options(tmp: &TempDir, config: DaemonConfig) -> DaemonStartOptions {
    DaemonStartOptions {
        data_dir: tmp.0.clone(),
        config,
        startup_pairing: StartupPairingPolicy::Always,
        oracle_override: Some(Arc::new(DummyOracle)),
    }
}

#[tokio::test]
async fn oversized_route_fails_before_new_identity_and_pair_create_leaves_no_ticket() -> TestResult
{
    let tmp = TempDir::new("pairing-budget")?;
    let layout = ServerLayout::new(&tmp.0);
    let mut cfg = durable_config();
    cfg.server.iroh.enabled = true;
    cfg.server.iroh.relay_mode = IrohRelayMode::Custom;
    cfg.server.iroh.relay_urls = vec![format!(
        "https://{}.{}.{}.test",
        "a".repeat(60),
        "b".repeat(60),
        "c".repeat(43)
    )];
    assert!(matches!(ServerDaemon::start(boot_options(&tmp, cfg)).await,
        Err(ServerError::Validation(msg)) if msg.contains("255 bytes")
    ));
    assert!(!Keystore::from_layout(&layout).is_initialized());

    let mut daemon = ServerDaemon::start(boot_options(&tmp, durable_config())).await?;
    assert!(daemon.take_generated_recovery_key().is_some());
    let uri = &daemon
        .startup_pairing()
        .ok_or("expected startup ticket")?
        .uri;
    let paired = OMachineClient::pair_from_uri(uri, PairOptions::default()).await?;
    let mut request = CreatePairingRequest::full_peer();
    request.endpoints = Some(vec![format!("https://{}", "a".repeat(256))]);
    assert!(paired.client.pairing().create(&request).await.is_err());
    assert!(paired.client.pairing().list().await?.is_empty());
    daemon.shutdown().await?;
    let mut restart = boot_options(&tmp, durable_config());
    restart.startup_pairing = StartupPairingPolicy::Never;
    let daemon = ServerDaemon::start(restart).await?;
    assert!(daemon.kernel().gateway().list_pairing_tickets().is_empty());
    daemon.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn late_first_boot_error_retains_a_redacted_working_recovery_key() -> TestResult {
    let tmp = TempDir::new("recovery-delivery")?;
    let layout = ServerLayout::new(&tmp.0);
    fs::create_dir_all(layout.sqlite_db_path())?;
    let Err(err) = ServerDaemon::start(boot_options(&tmp, durable_config())).await else {
        return Err("SQLite path is a directory".into());
    };
    let ServerError::FirstBoot { recovery_key, .. } = &err else {
        return Err(err.into());
    };
    let rendered = format!("{err} {err:?} {:?}", std::error::Error::source(&err));
    assert!(!rendered.contains(&recovery_key.to_recovery_string()));
    let keystore = Keystore::from_layout(&layout);
    keystore.rotate_offline(recovery_key, kernel::SystemClock::new().now_ms())?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delayed_relay_refreshes_the_same_ticket_and_preserves_manual_addresses() -> TestResult {
    let tmp = TempDir::new("late-relay")?;
    let (allow, ready) = tokio::sync::watch::channel(false);
    let (relay_url, _relay) = spawn_offline_relay_server(HoldRelayConnections(ready)).await?;
    let mut cfg = durable_config();
    cfg.server.iroh.enabled = true;
    cfg.server.iroh.relay_mode = IrohRelayMode::Custom;
    cfg.server.iroh.relay_urls = vec![relay_url.clone()];
    let mut daemon = ServerDaemon::start(boot_options(&tmp, cfg)).await?;
    let original = daemon
        .startup_pairing()
        .ok_or("missing direct ticket")?
        .clone();
    assert!(daemon.iroh_endpoint_uri().is_none());
    assert_eq!(original.ticket.endpoints, [daemon.local_http_url()]);
    let manual = "https://manual.example.com".to_owned();
    daemon
        .kernel()
        .gateway()
        .update_identity_profile(IdentityProfilePatch {
            endpoints: Some(vec![manual.clone()]),
            ..Default::default()
        })
        .await?;

    allow.send(true)?;
    let refreshed = tokio::time::timeout(Duration::from_secs(20), daemon.next_startup_pairing())
        .await??
        .ok_or("no refreshed ticket")?
        .clone();
    assert_eq!(refreshed.summary, original.summary);
    assert_eq!(refreshed.ticket.code, original.ticket.code);
    let live_uri = daemon
        .iroh_endpoint_uri()
        .ok_or("missing active Iroh route")?;
    assert!(live_uri.contains(&relay_url));
    assert!(refreshed.ticket.endpoints.contains(&live_uri));
    let current = daemon.kernel().gateway().identity_snapshot(None)?;
    assert_eq!(
        current.profile.profile.endpoints,
        [manual, live_uri.clone()]
    );
    let direct = refreshed
        .ticket
        .direct_only()
        .ok_or("missing compatibility route")?;
    assert_eq!(direct, original.ticket);
    let paired = OMachineClient::pair_from_uri(&direct.to_uri()?, PairOptions::default()).await?;
    assert!(
        OMachineClient::pair_from_uri(&refreshed.uri, PairOptions::default())
            .await
            .is_err()
    );
    let replacement = "https://new.example.com".to_owned();
    let profile = paired
        .client
        .identity()
        .update_profile(&IdentityProfilePatch {
            endpoints: Some(vec![replacement.clone()]),
            ..Default::default()
        })
        .await?;
    assert_eq!(profile.profile.endpoints, [replacement, live_uri.clone()]);
    let issued = paired
        .client
        .pairing()
        .create(&CreatePairingRequest::full_peer())
        .await?;
    assert_eq!(issued.ticket.endpoints, profile.profile.endpoints);
    let doctor = paired.client.host().doctor().await?;
    assert!(
        doctor
            .checks
            .iter()
            .any(|check| check.name == "iroh_transport"
                && check.status == DoctorStatus::Pass
                && check.summary.contains(&live_uri))
    );
    daemon.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn private_listener_without_relay_omits_bare_ids_and_doctor_rechecks_key() -> TestResult {
    let tmp = TempDir::new("iroh-doctor")?;
    let mut cfg = durable_config();
    cfg.server.iroh.enabled = true;
    cfg.server.iroh.relay_mode = IrohRelayMode::Disabled;
    let daemon = ServerDaemon::start(boot_options(&tmp, cfg)).await?;
    let startup = daemon.startup_pairing().ok_or("expected local route")?;
    assert!(daemon.iroh_endpoint_uri().is_none());
    assert_eq!(startup.ticket.endpoints, [daemon.local_http_url()]);
    let paired = OMachineClient::pair_from_uri(&startup.uri, PairOptions::default()).await?;
    let status = async || -> Result<DoctorStatus, Box<dyn std::error::Error>> {
        let doctor = paired.client.host().doctor().await?;
        Ok(doctor
            .checks
            .into_iter()
            .find(|c| c.name == "iroh_transport")
            .ok_or("missing transport diagnostics")?
            .status)
    };
    assert_eq!(status().await?, DoctorStatus::Warn);
    let key = Keystore::from_layout(daemon.layout()).iroh_key_path();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&key, fs::Permissions::from_mode(0o644))?;
        assert_eq!(status().await?, DoctorStatus::Fail);
        fs::set_permissions(&key, fs::Permissions::from_mode(0o600))?;
    }
    fs::remove_file(key)?;
    assert_eq!(status().await?, DoctorStatus::Fail);
    daemon.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn startup_uses_the_current_listener_without_overwriting_a_manual_profile() -> TestResult {
    let tmp = TempDir::new("stale-profile")?;
    let mut first = boot_options(&tmp, durable_config());
    first.startup_pairing = StartupPairingPolicy::Never;
    let old = "https://old.example.com".to_owned();
    first.config.server.advertised_endpoints = vec![old.clone()];
    let daemon = ServerDaemon::start(first).await?;
    daemon.shutdown().await?;

    let mut config = durable_config();
    "0.0.0.0:0".clone_into(&mut config.server.bind);
    let daemon = ServerDaemon::start(boot_options(&tmp, config)).await?;
    let startup = daemon.startup_pairing().ok_or("missing startup ticket")?;
    assert!(startup.ticket.endpoints[0].starts_with("http://127.0.0.1:"));
    let paired = OMachineClient::pair_from_uri(&startup.uri, PairOptions::default()).await?;
    assert_eq!(paired.identity.profile.profile.endpoints, [old]);
    daemon.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn failed_serve_delivers_the_first_key_to_the_requested_file_only() -> TestResult {
    let tmp = TempDir::new("failed-serve")?;
    let layout = ServerLayout::new(&tmp.0);
    fs::create_dir_all(layout.sqlite_db_path())?;
    let handoff = tmp.0.join("handoff");
    let output = tokio::time::timeout(
        Duration::from_secs(20),
        tokio::process::Command::new(env!("CARGO_BIN_EXE_oms"))
            .env_clear()
            .kill_on_drop(true)
            .args(["serve", "--bind", "127.0.0.1:0", "--data-dir"])
            .arg(&tmp.0)
            .arg("--recovery-key-file")
            .arg(&handoff)
            .output(),
    )
    .await??;
    assert!(!output.status.success());
    let metadata = fs::metadata(handoff)?;
    assert!(metadata.len() > 0);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
    }
    for stream in [&output.stdout, &output.stderr] {
        assert!(!String::from_utf8_lossy(stream).contains(kernel::identity::RECOVERY_KEY_PREFIX));
    }
    Ok(())
}
