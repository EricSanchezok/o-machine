// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Full closed-loop lifecycle tests against the real `o-machine-server` runtime (`ServerDaemon`),
//! `0600` `Keystore`, automatic startup peer pairing policy, and offline KERI pre-rotation.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read as _, Write as _};
use std::net::TcpListener as StdTcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use gateway::{CreatePairingRequest, GatewayError, OMachineClient, PairOptions};
use kernel::oracle::{FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle};
use kernel::store::BlobStore;
use kernel::telemetry::Usage;
use kernel::{CancelToken, SystemClock};
use o_machine_server::cli::config::{ConfigCommand, ConfigProbeArgs};
use o_machine_server::cli::init::{InitParams, execute_init};
use o_machine_server::cli::{Command, dispatch};
use o_machine_server::{
    DaemonConfig, DaemonStartOptions, Keystore, ProviderEntry, SIGNING_KEY_FILE, ServerDaemon,
    ServerLayout, StartupPairingPolicy, custom_provider_env_var,
};
use oracle::WireProtocol;
use proto::SourceId;
use proto::event::{AssistantTurn, Part};
use proto::identity::{FieldPatch, IdentityProfilePatch};

use crate::TestResult;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Result<Self, std::io::Error> {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "omachine-server-test-{prefix}-{}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct DummyOracle;

#[async_trait]
impl Oracle for DummyOracle {
    fn model(&self, id: &str) -> Option<ModelSpec> {
        Some(ModelSpec::fallback(id))
    }

    fn models(&self) -> Vec<ModelSpec> {
        vec![ModelSpec::fallback("default")]
    }

    async fn infer(
        &self,
        req: InferRequest<'_>,
        _blobs: &dyn BlobStore,
        _cancel: &CancelToken,
        _on_delta: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        Ok(InferOutcome {
            turn: AssistantTurn {
                parts: vec![Part::text("ok")],
                reasoning: Vec::new(),
                calls: Vec::new(),
            },
            usage: Usage {
                model: req.model.to_owned(),
                vendor: "dummy".to_owned(),
                input_tokens: 10,
                cached_read_tokens: 0,
                cached_write_tokens: 0,
                output_tokens: 4,
                reasoning_tokens: 0,
                cost_usd: None,
                ttft_ms: None,
                latency_ms: 1,
            },
            finish_reason: FinishReason::Stop,
        })
    }
}

fn ephemeral_config() -> DaemonConfig {
    let mut cfg = DaemonConfig::default();
    "127.0.0.1:0".clone_into(&mut cfg.server.bind);
    cfg.storage = o_machine_server::config::StorageSection::InMemory {};
    cfg
}

fn durable_config() -> DaemonConfig {
    let mut cfg = DaemonConfig::default();
    "127.0.0.1:0".clone_into(&mut cfg.server.bind);
    cfg
}

#[cfg(unix)]
#[test]
fn keystore_enforces_0600_permissions_on_signing_key() -> TestResult {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = TempDir::new("perms")?;
    let layout = ServerLayout::new(&tmp.0);
    let keystore = Keystore::from_layout(&layout);
    let now = SystemClock::new().now_ms();
    let _ = keystore.init(
        now,
        Some("Perm Test".to_owned()),
        None,
        vec!["http://127.0.0.1:8080".to_owned()],
        false,
    )?;

    let key_path = layout.identity_dir().join(SIGNING_KEY_FILE);
    let mode = fs::metadata(&key_path)?.permissions().mode() & 0o777;
    assert_eq!(
        mode, 0o600,
        "identity/signing.key must be created with 0600"
    );

    // Widening permissions to 0644 causes `Keystore::load` to refuse booting!
    fs::set_permissions(&key_path, fs::Permissions::from_mode(0o644))?;
    assert!(
        keystore.load().is_err(),
        "keystore must reject insecurely readable signing.key"
    );

    // Restoring 0600 allows loading cleanly.
    fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600))?;
    let loaded = keystore.load()?;
    assert_eq!(loaded.log.events.len(), 1);
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn server_closed_loop_peer_pairing_profile_update_and_offline_rotation() -> TestResult {
    let tmp = TempDir::new("lifecycle")?;

    // 1. Default AutoIfNoTokens mints an open peer QR automatically on first boot.
    let mut daemon = ServerDaemon::start(DaemonStartOptions {
        data_dir: tmp.0.clone(),
        config: ephemeral_config(),
        startup_pairing: StartupPairingPolicy::AutoIfNoTokens,
        oracle_override: Some(Arc::new(DummyOracle)),
    })
    .await?;

    assert_eq!(daemon.preflight().storage_backend, "in_memory");
    assert!(daemon.preflight().storage_volatile);
    assert!(daemon.layout().identity_dir().is_dir());
    assert!(
        daemon
            .layout()
            .sqlite_db_path()
            .parent()
            .is_some_and(std::path::Path::is_dir)
    );
    assert!(daemon.layout().workspace_dir().is_dir());

    let original_id = daemon.machine_id().clone();
    let recovery_key = daemon
        .take_generated_recovery_key()
        .ok_or("first boot must emit one-time RecoveryKey")?;
    let startup_uri = daemon
        .startup_pairing()
        .ok_or("AutoIfNoTokens must mint ticket when token_count == 0")?
        .uri
        .clone();

    // 2. Peer A (Mac) redeems open startup QR -> derives `cli:mac` & persists label.
    let device_a = OMachineClient::pair_from_uri(
        &startup_uri,
        PairOptions::for_surface("cli", Some("Mac".to_owned())),
    )
    .await?;
    assert_eq!(device_a.machine_id, original_id);
    assert_eq!(device_a.source_id.as_str(), "cli:mac");
    assert_eq!(device_a.label.as_deref(), Some("Mac"));
    assert!(device_a.planes.control);
    assert_eq!(device_a.client.tokens().list().await?.len(), 1);

    // 3. Peer A issues pinned Data-only ticket for a restricted phone bridge.
    let b_ticket = device_a
        .client
        .pairing()
        .create(&CreatePairingRequest::data_only(Some(SourceId::new(
            "mobile:iphone",
        )?)))
        .await?;
    let device_b =
        OMachineClient::pair_from_uri(&b_ticket.uri, PairOptions::with_label("iPhone")).await?;
    assert_eq!(device_b.machine_id, original_id);
    assert!(device_b.planes.data);
    assert!(!device_b.planes.control);
    assert!(matches!(
        device_b
            .client
            .control("status", serde_json::json!({}))
            .await,
        Err(GatewayError::Forbidden(_))
    ));

    // 4. Peer A updates display_name & handle -> persisted cleanly on graceful shutdown!
    let updated = device_a
        .client
        .identity()
        .update_profile(&IdentityProfilePatch {
            display_name: FieldPatch::Set("Eric's Emily".to_owned()),
            handle: FieldPatch::Set("emily.eric.dev".to_owned()),
            endpoints: None,
        })
        .await?;
    assert_eq!(updated.profile.version, 2);
    daemon.shutdown().await?;

    // 5. Offline Recovery Key rotation preserves exact MachineId while superseding hot key (`seq = 1`)!
    let rotated = Keystore::from_layout(&ServerLayout::new(&tmp.0))
        .rotate_offline(&recovery_key, SystemClock::new().now_ms())?;
    assert_eq!(rotated.log.machine_id, original_id);
    assert_eq!(rotated.log.events.len(), 2);

    // 6. Verify StartupPairingPolicy::Never suppresses ticket minting cleanly.
    let silent = ServerDaemon::start(DaemonStartOptions {
        data_dir: tmp.0.clone(),
        config: ephemeral_config(),
        startup_pairing: StartupPairingPolicy::Never,
        oracle_override: Some(Arc::new(DummyOracle)),
    })
    .await?;
    assert!(silent.startup_pairing().is_none());
    silent.shutdown().await?;

    // 7. Restart with AutoIfNoTokens -> verifies rotated identity & preserved profile live!
    let restarted = ServerDaemon::start(DaemonStartOptions {
        data_dir: tmp.0.clone(),
        config: ephemeral_config(),
        startup_pairing: StartupPairingPolicy::AutoIfNoTokens,
        oracle_override: Some(Arc::new(DummyOracle)),
    })
    .await?;
    assert_eq!(restarted.machine_id(), &original_id);
    let uri2 = restarted
        .startup_pairing()
        .ok_or("restarted startup ticket missing")?
        .uri
        .clone();
    let verified_client = OMachineClient::pair_from_uri(&uri2, PairOptions::default()).await?;
    let live_snap = verified_client.client.identity().fetch(true).await?;
    assert_eq!(live_snap.machine_id, original_id);
    assert_eq!(live_snap.log.events.len(), 2);
    assert_eq!(
        live_snap.profile.profile.display_name.as_deref(),
        Some("Eric's Emily")
    );
    assert_eq!(
        live_snap.profile.profile.handle.as_deref(),
        Some("emily.eric.dev")
    );

    restarted.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn durable_sqlite_fs_persists_tokens_slots_blobs_and_blocks_duplicate_daemon() -> TestResult {
    let tmp = TempDir::new("durable-restart")?;

    // 1. Boot with default durable `sqlite_fs` backend -> AutoIfNoTokens mints initial QR.
    let daemon1 = ServerDaemon::start(DaemonStartOptions {
        data_dir: tmp.0.clone(),
        config: durable_config(),
        startup_pairing: StartupPairingPolicy::AutoIfNoTokens,
        oracle_override: Some(Arc::new(DummyOracle)),
    })
    .await?;
    assert_eq!(daemon1.preflight().storage_backend, "sqlite_fs");
    assert!(!daemon1.preflight().storage_volatile);

    // 2. Launching a second `ServerDaemon` against the same `data_dir` fails fast on `oms.lock`.
    let Err(dup_err) = ServerDaemon::start(DaemonStartOptions {
        data_dir: tmp.0.clone(),
        config: durable_config(),
        startup_pairing: StartupPairingPolicy::Never,
        oracle_override: Some(Arc::new(DummyOracle)),
    })
    .await
    else {
        return Err("second daemon on same data_dir should have been blocked".into());
    };
    assert!(
        dup_err.to_string().contains("oms.lock"),
        "expected oms.lock conflict error, got: {dup_err}"
    );

    // 3. Pair device, persist a static slot and a blob, then gracefully shut down.
    let uri = daemon1
        .startup_pairing()
        .ok_or("expected initial startup pairing ticket")?
        .uri
        .clone();
    let paired = OMachineClient::pair_from_uri(
        &uri,
        PairOptions {
            device_label: Some("MacBook-Restart-Test".to_owned()),
            device_kind: Some("cli".to_owned()),
            source_id: None,
            ..PairOptions::default()
        },
    )
    .await?;
    paired
        .client
        .slots()
        .put("persona", "Remember everything across restarts.")
        .await?;
    let receipt = paired
        .client
        .blobs()
        .upload(proto::event::BlobData::new(
            "text/plain",
            Some("memo.txt".to_owned()),
            b"persisted-memo".as_slice(),
        ))
        .await?;
    daemon1.shutdown().await?;

    // 4. Restart fresh ServerDaemon against the same `data_dir`:
    //    - AutoIfNoTokens must NOT mint a fresh QR because the paired token survived!
    //    - The original bearer token authenticates directly and reads back persisted state & blob!
    let daemon2 = ServerDaemon::start(DaemonStartOptions {
        data_dir: tmp.0.clone(),
        config: durable_config(),
        startup_pairing: StartupPairingPolicy::AutoIfNoTokens,
        oracle_override: Some(Arc::new(DummyOracle)),
    })
    .await?;
    assert!(
        daemon2.startup_pairing().is_none(),
        "restarted durable server with persisted token must not mint a bootstrap QR"
    );

    let reconnected = OMachineClient::new(gateway::ClientConfig::new(
        daemon2.local_http_url(),
        paired.token,
    ))?;
    let tokens = reconnected.tokens().list().await?;
    assert_eq!(tokens.len(), 1);
    assert_eq!(
        tokens[0].policy.label.as_deref(),
        Some("MacBook-Restart-Test")
    );

    let slots = reconnected.slots().list().await?;
    assert_eq!(slots.len(), 1);
    assert_eq!(slots[0].slot_id, "persona");
    assert_eq!(slots[0].content, "Remember everything across restarts.");

    let downloaded = reconnected.blobs().download(&receipt.id).await?;
    assert_eq!(downloaded.bytes.as_ref(), b"persisted-memo");

    daemon2.shutdown().await?;
    Ok(())
}

fn read_http_head(stream: &mut std::net::TcpStream) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0_u8; 1024];
    while buf.len() < 8 * 1024 {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    Ok(buf)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn config_probe_resolves_0600_secrets_env_and_verifies_mock_upstream() -> TestResult {
    let listener = StdTcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;

    let mock_handle = std::thread::spawn(move || -> Result<String, std::io::Error> {
        let (mut stream, _) = listener.accept()?;
        stream.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
        let buf = read_http_head(&mut stream)?;
        let req_text = String::from_utf8_lossy(&buf).into_owned();
        let body = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"OK\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(resp.as_bytes())?;
        stream.flush()?;
        Ok(req_text)
    });

    let tmp = TempDir::new("probe")?;
    let layout = ServerLayout::new(&tmp.0);
    let env_var = custom_provider_env_var("localmock");
    let mut cfg = DaemonConfig::default();
    "localmock/test-v1".clone_into(&mut cfg.kernel.default_model);
    cfg.oracle.discover_from_env = false;
    cfg.oracle.providers.insert(
        "localmock".to_owned(),
        ProviderEntry {
            protocol: WireProtocol::OpenAiChat,
            base_url: format!("http://{addr}/v1"),
            api_key: Some(format!("${{{env_var}}}")),
            headers: BTreeMap::new(),
            models: BTreeMap::new(),
        },
    );

    let init = execute_init(
        InitParams {
            data_dir: tmp.0.clone(),
            config_path: layout.default_config_path(),
            config: cfg,
            display_name: None,
            handle: None,
            secret_entries: BTreeMap::from([(env_var, "sk-probe-secret-777".to_owned())]),
            force: false,
        },
        SystemClock::new().now_ms(),
    )?;
    assert!(init.secrets_written);
    assert!(!fs::read_to_string(&init.config_path)?.contains("sk-probe-secret-777"));

    dispatch(Command::Config {
        command: ConfigCommand::Probe(ConfigProbeArgs {
            data_dir: tmp.0.clone(),
            config: None,
            model: None,
            timeout_secs: 5,
        }),
    })
    .await?;

    let captured_req = mock_handle
        .join()
        .map_err(|_| "mock HTTP server thread panicked")??;
    assert!(
        captured_req
            .to_ascii_lowercase()
            .contains("authorization: bearer sk-probe-secret-777"),
        "upstream probe request did not carry secrets.env bearer token: {captured_req}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn crash_after_identity_and_config_patch_preserves_both_and_blocks_offline_identity_update()
-> TestResult {
    use o_machine_server::cli::identity::{IdentityCommand, IdentityUpdateArgs};

    let tmp = TempDir::new("crash-durability")?;

    let daemon1 = ServerDaemon::start(DaemonStartOptions {
        data_dir: tmp.0.clone(),
        config: durable_config(),
        startup_pairing: StartupPairingPolicy::AutoIfNoTokens,
        oracle_override: Some(Arc::new(DummyOracle)),
    })
    .await?;

    // 1. Offline `oms identity update` MUST fail fast on `oms.lock` while `daemon1` is running.
    let lock_err = dispatch(Command::Identity {
        command: IdentityCommand::Update(IdentityUpdateArgs {
            data_dir: tmp.0.clone(),
            name: Some("Concurrent Offline Race".to_owned()),
            clear_name: false,
            handle: None,
            clear_handle: false,
            endpoints: Vec::new(),
        }),
    })
    .await
    .err()
    .ok_or("expected offline identity update to fail while oms.lock is held")?;
    assert!(
        lock_err.to_string().contains("oms.lock"),
        "expected oms.lock conflict error, got: {lock_err}"
    );

    // 2. Pair a peer, apply BOTH `identity.update_profile` and non-slot `config.patch`.
    let uri = daemon1
        .startup_pairing()
        .ok_or("expected startup pairing ticket")?
        .uri
        .clone();
    let paired = OMachineClient::pair_from_uri(
        &uri,
        PairOptions {
            device_label: Some("Crash-Test-Client".to_owned()),
            device_kind: Some("cli".to_owned()),
            source_id: None,
            ..PairOptions::default()
        },
    )
    .await?;

    let patched_profile = paired
        .client
        .identity()
        .update_profile(&IdentityProfilePatch {
            display_name: FieldPatch::Set("Crash Proof Machine".to_owned()),
            handle: FieldPatch::Set("crash.proof".to_owned()),
            endpoints: None,
        })
        .await?;
    assert_eq!(patched_profile.profile.version, 2);

    let patched_cfg = paired
        .client
        .config()
        .patch(&proto::runtime::RuntimeConfigPatch {
            default_model: Some("patched/main-model".to_owned()),
            bot_model: FieldPatch::Set("patched/bot-model".to_owned()),
            stuck_warn_threshold: Some(7),
            bot_roster_size: Some(96),
            ..proto::runtime::RuntimeConfigPatch::default()
        })
        .await?;
    assert_eq!(patched_cfg.default_model, "patched/main-model");

    // 3. Simulate an ungraceful process crash: drop `daemon1` WITHOUT calling `shutdown()`!
    drop(daemon1);

    // 4. Restart a fresh `ServerDaemon` against the exact same `data_dir`.
    //    Both `identity_profile.json` (version 2) and non-slot `config.patch` MUST survive!
    let daemon2 = ServerDaemon::start(DaemonStartOptions {
        data_dir: tmp.0.clone(),
        config: durable_config(),
        startup_pairing: StartupPairingPolicy::AutoIfNoTokens,
        oracle_override: Some(Arc::new(DummyOracle)),
    })
    .await?;

    let reconnected = OMachineClient::new(gateway::ClientConfig::new(
        daemon2.local_http_url(),
        paired.token,
    ))?;
    let identity_after = reconnected.identity().fetch(true).await?;
    assert_eq!(identity_after.profile.profile.version, 2);
    assert_eq!(
        identity_after.profile.profile.display_name.as_deref(),
        Some("Crash Proof Machine")
    );
    assert_eq!(
        identity_after.profile.profile.handle.as_deref(),
        Some("crash.proof")
    );

    let cfg_after = reconnected.config().get().await?;
    assert_eq!(cfg_after.default_model, "patched/main-model");
    assert_eq!(cfg_after.bot_model.as_deref(), Some("patched/bot-model"));
    assert_eq!(cfg_after.stuck_warn_threshold, 7);
    assert_eq!(cfg_after.bot_roster_size, 96);

    daemon2.shutdown().await?;
    Ok(())
}

async fn spawn_offline_relay_server()
-> Result<(String, iroh_relay::server::Server), Box<dyn std::error::Error>> {
    use std::net::{Ipv4Addr, TcpListener as StdTcpListener};

    use iroh_relay::server::{
        RelayConfig as RelayServerConfig, RelayUrls, Server as RelayServer,
        ServerConfig as RelayHostConfig,
    };

    let relay_listener = StdTcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let relay_addr = relay_listener.local_addr()?;
    let relay_url = format!("http://{relay_addr}");
    let mut relay_cfg = RelayServerConfig::from_http_listener(relay_listener)?;
    relay_cfg.key_cache_capacity = Some(128);
    relay_cfg.relay_urls = Some(RelayUrls::new([relay_url.parse()?])?);
    let mut host_cfg = RelayHostConfig::default();
    host_cfg.relay = Some(relay_cfg);
    let server = RelayServer::spawn(host_cfg).await?;
    Ok((relay_url, server))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn iroh_transport_daemon_lifecycle_pairing_profile_sync_and_doctor() -> TestResult {
    use gateway::{ConnectionTransport, DoctorStatus, IrohRelayMode};

    let (relay_url, _relay_server) = spawn_offline_relay_server().await?;
    let tmp = TempDir::new("iroh-lifecycle")?;
    let mut cfg = durable_config();
    cfg.server.iroh.enabled = true;
    cfg.server.iroh.relay_mode = IrohRelayMode::Custom;
    cfg.server.iroh.relay_urls = vec![relay_url.clone()];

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
        .ok_or("expected active iroh_endpoint_uri")?
        .to_owned();
    assert!(proto::is_iroh_endpoint(&iroh_uri) && iroh_uri.contains(&relay_url));
    let startup_ticket = &daemon1
        .startup_pairing()
        .ok_or("expected startup pairing ticket")?
        .ticket;
    assert!(startup_ticket.endpoints.iter().any(|ep| ep == &iroh_uri));

    // Pair strictly over `iroh://` and verify live `host.doctor` reports active Iroh transport.
    let mut iroh_only_ticket = startup_ticket.clone();
    iroh_only_ticket.endpoints = vec![iroh_uri.clone()];
    let paired = OMachineClient::pair(
        &iroh_only_ticket,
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
    assert_eq!(daemon2.iroh_endpoint_uri(), Some(iroh_uri.as_str()));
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
