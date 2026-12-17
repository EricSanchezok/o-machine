// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end integration tests for the host `oracle.*` Control Plane (`OracleHost`):
//! remote provider/route CRUD, encrypted `oracle.vault` isolation, draft probing (including
//! server-side reuse of stored credentials), `RuntimeChanged(Oracle)` notifications, full
//! cross-restart persistence without mutating `config.toml` or `secrets.env`, bootstrap
//! tombstone + `reset` restoration, and security validation negative cases.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gateway::{
    ClientConfig, DraftProviderProbe, GatewayError, InferenceGenerateRequest, ModelOverride,
    OMachineClient, OracleProbeRequest, ProviderOrigin, ProviderPutRequest, RoutePutRequest,
    RouteTarget, RuntimeChangeKind, SignalConnection, WireProtocol,
};
use kernel::gateway::TokenPolicy;
use o_machine_server::{
    DaemonConfig, DaemonStartOptions, ProviderEntry, RouteEntry, ServerDaemon, ServerLayout,
    StartupPairingPolicy,
};
use proto::SourceId;
use proto::event::Part;
use proto::identity::FieldPatch;
use proto::runtime::RuntimeConfigPatch;
use proto::signal::{Signal, SignalFilter, SignalTopic};
use proto::wire::SignalServerFrame;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use crate::TestResult;

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Result<Self, std::io::Error> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "om-oracle-host-{prefix}-{}-{nanos}",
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

async fn read_http_head(stream: &mut tokio::net::TcpStream) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0_u8; 1024];
    while buf.len() < 8 * 1024 {
        let n = stream.read(&mut chunk).await?;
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

struct MockLlmServer {
    base_url: String,
    observed_requests: Arc<Mutex<Vec<String>>>,
    task: JoinHandle<()>,
}

impl MockLlmServer {
    async fn start() -> Result<Self, std::io::Error> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let observed_requests = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&observed_requests);

        let task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let log = Arc::clone(&log);
                tokio::spawn(async move {
                    let Ok(buf) = read_http_head(&mut stream).await else {
                        return;
                    };
                    if buf.is_empty() {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf).into_owned();
                    let lower = req.to_ascii_lowercase();
                    if let Ok(mut guard) = log.lock() {
                        guard.push(req);
                    }
                    let authorized = lower.contains("authorization: bearer sk-draft-111")
                        || lower.contains("authorization: bearer sk-managed-999");
                    let resp = if authorized {
                        let sse = concat!(
                            "data: {\"id\":\"cmpl-1\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"pong-from-mock\"},\"finish_reason\":null}]}\n\n",
                            "data: {\"id\":\"cmpl-1\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":6,\"completion_tokens\":3}}\n\n",
                            "data: [DONE]\n\n"
                        );
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                            sse.len()
                        )
                    } else {
                        let body = r#"{"error":{"message":"invalid key","type":"auth_error"}}"#;
                        format!(
                            "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                    };
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });

        Ok(Self {
            base_url: format!("http://{addr}/v1"),
            observed_requests,
            task,
        })
    }

    fn requests(&self) -> Vec<String> {
        self.observed_requests
            .lock()
            .map_or_else(|_| Vec::new(), |g| g.clone())
    }
}

impl Drop for MockLlmServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn build_test_config(mock_url: &str) -> DaemonConfig {
    let mut cfg = DaemonConfig::default();
    "127.0.0.1:0".clone_into(&mut cfg.server.bind);
    cfg.oracle.discover_from_env = false;
    cfg.oracle.providers.insert(
        "bootmock".to_owned(),
        ProviderEntry {
            protocol: WireProtocol::OpenAiChat,
            base_url: mock_url.to_owned(),
            api_key: Some("sk-managed-999".to_owned()),
            headers: BTreeMap::from([
                ("X-Boot-Public".to_owned(), "visible".to_owned()),
                ("X-Boot-Secret".to_owned(), "boot-hidden-val".to_owned()),
            ]),
            models: BTreeMap::from([("boot-model".to_owned(), ModelOverride::default())]),
        },
    );
    cfg.oracle.routes.insert(
        "bootroute".to_owned(),
        vec![RouteEntry {
            provider: "bootmock".to_owned(),
            model: "boot-model".to_owned(),
        }],
    );
    cfg
}

#[tokio::test]
async fn oracle_host_remote_crud_draft_probe_vault_isolation_restart_and_tombstone_reset()
-> TestResult {
    let mock = MockLlmServer::start().await?;
    let tmp = TempDir::new("full-lifecycle")?;
    let layout = ServerLayout::new(&tmp.0);
    layout.ensure_directories(false)?;

    let cfg = build_test_config(&mock.base_url);
    let config_toml = toml::to_string_pretty(&cfg)?;
    let config_path = layout.default_config_path();
    fs::write(&config_path, &config_toml)?;
    let secrets_env_path = layout.secrets_env_path();
    let initial_secrets_env = "# user managed baseline\nDUMMY_VAR=keep-me\n";
    fs::write(&secrets_env_path, initial_secrets_env)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&secrets_env_path, fs::Permissions::from_mode(0o600))?;
    }

    let daemon = ServerDaemon::start(DaemonStartOptions {
        data_dir: tmp.0.clone(),
        config: cfg.clone(),
        startup_pairing: StartupPairingPolicy::Never,
        oracle_override: None,
    })
    .await?;

    let token = "tok-oracle-admin-e2e";
    daemon
        .kernel()
        .gateway()
        .put_token(
            "tok-oracle-admin-id",
            token,
            TokenPolicy::full(SourceId::new("cli:admin")?),
        )
        .await?;
    let client = OMachineClient::new(ClientConfig::new(daemon.local_http_url(), token))?;

    let mut sig = client
        .connect_signals(SignalFilter::topics([SignalTopic::Runtime]))
        .await?;
    verify_boot_introspection_and_draft_probe(&client, &mock).await?;
    verify_remote_put_vault_isolation_and_inference(&client, &mock, &layout, &mut sig).await?;
    verify_security_rejections(&client, &mock.base_url).await?;

    sig.close().await;
    daemon.shutdown().await?;

    // Assert config.toml and secrets.env were NEVER modified by remote RPCs.
    assert_eq!(fs::read_to_string(&config_path)?, config_toml);
    assert_eq!(fs::read_to_string(&secrets_env_path)?, initial_secrets_env);

    // Boot #2: verify cross-restart persistence, bootstrap tombstones, reset, and catalog browse.
    let daemon2 = ServerDaemon::start(DaemonStartOptions {
        data_dir: tmp.0.clone(),
        config: cfg,
        startup_pairing: StartupPairingPolicy::Never,
        oracle_override: None,
    })
    .await?;
    let client2 = OMachineClient::new(ClientConfig::new(daemon2.local_http_url(), token))?;
    verify_restart_recovery_and_tombstone_reset(&client2).await?;

    daemon2.shutdown().await?;
    Ok(())
}

async fn verify_boot_introspection_and_draft_probe(
    client: &OMachineClient,
    mock: &MockLlmServer,
) -> TestResult {
    let status = client.status().await?;
    let ns_names: Vec<&str> = status
        .control_services
        .iter()
        .map(|n| n.namespace.as_str())
        .collect();
    assert!(ns_names.contains(&"ext"));
    assert!(ns_names.contains(&"oracle"));
    let controls = client.runtime().controls().await?;
    let oracle_svc = controls
        .iter()
        .find(|s| s.namespace == "oracle")
        .ok_or("missing oracle control service")?;
    assert!(oracle_svc.actions.iter().any(|a| a.name == "provider.list"));
    assert!(oracle_svc.actions.iter().any(|a| a.name == "probe"));
    let ext_svc = controls
        .iter()
        .find(|s| s.namespace == "ext")
        .ok_or("missing ext control service")?;
    assert!(ext_svc.actions.iter().any(|a| a.name == "list"));
    assert!(ext_svc.actions.iter().any(|a| a.name == "config.get"));

    let boot_detail = client.oracle().provider("bootmock").await?;
    assert_eq!(boot_detail.summary.origin, ProviderOrigin::Config);
    assert!(boot_detail.summary.enabled && !boot_detail.summary.overridden);
    assert!(boot_detail.summary.has_api_key);
    assert_eq!(
        boot_detail.headers.get("X-Boot-Public").map(String::as_str),
        Some("visible")
    );
    assert!(!boot_detail.headers.contains_key("X-Boot-Secret"));
    assert_eq!(
        boot_detail.summary.secret_header_keys,
        vec!["X-Boot-Secret".to_owned()]
    );

    let draft_report = client
        .oracle()
        .probe(&OracleProbeRequest {
            model: "draft-model-1".to_owned(),
            timeout_ms: Some(5_000),
            draft_provider: Some(DraftProviderProbe {
                protocol: WireProtocol::OpenAiChat,
                base_url: mock.base_url.clone(),
                api_key: FieldPatch::Set("sk-draft-111".to_owned()),
                reuse_secrets_from_provider: None,
                headers: BTreeMap::new(),
                secret_headers: BTreeMap::new(),
            }),
        })
        .await?;
    assert!(draft_report.reply_preview.contains("pong-from-mock"));
    assert!(
        client
            .oracle()
            .providers()
            .await?
            .iter()
            .all(|p| p.id != "draft")
    );
    Ok(())
}

async fn verify_remote_put_vault_isolation_and_inference(
    client: &OMachineClient,
    mock: &MockLlmServer,
    layout: &ServerLayout,
    sig: &mut SignalConnection,
) -> TestResult {
    let put_res = client
        .oracle()
        .put_provider(&ProviderPutRequest {
            id: "cloudmock".to_owned(),
            protocol: WireProtocol::OpenAiChat,
            base_url: mock.base_url.clone(),
            api_key: FieldPatch::Set("sk-managed-999".to_owned()),
            headers: Some(BTreeMap::from([(
                "X-App-Name".to_owned(),
                "o-machine".to_owned(),
            )])),
            secret_headers: Some(BTreeMap::from([(
                "X-Secret-Token".to_owned(),
                FieldPatch::Set("sh-top-secret-42".to_owned()),
            )])),
            models: Some(BTreeMap::from([(
                "mock-chat-1".to_owned(),
                ModelOverride::default(),
            )])),
            enabled: Some(true),
        })
        .await?;
    assert!(put_res.created && put_res.provider.summary.has_api_key);
    assert_eq!(put_res.provider.summary.origin, ProviderOrigin::Managed);
    assert_eq!(
        put_res.provider.summary.secret_header_keys,
        vec!["X-Secret-Token".to_owned()]
    );
    assert!(!put_res.provider.headers.contains_key("X-Secret-Token"));

    let sig_frame = tokio::time::timeout(Duration::from_secs(3), sig.recv())
        .await?
        .ok_or("signal stream closed unexpectedly")??;
    assert_eq!(
        sig_frame,
        SignalServerFrame::Signal {
            signal: Signal::RuntimeChanged {
                kind: RuntimeChangeKind::Oracle,
            },
        }
    );

    let vault_bytes = fs::read(layout.secrets_dir().join("oracle.vault"))?;
    let vault_lossy = String::from_utf8_lossy(&vault_bytes);
    assert!(!vault_lossy.contains("sk-managed-999"));
    assert!(!vault_lossy.contains("sh-top-secret-42"));

    let Err(secret_rpc_err) = client
        .secrets()
        .get(Some("oracle"), "provider:cloudmock")
        .await
    else {
        return Err("generic secret.get must reject reserved 'oracle' namespace".into());
    };
    assert!(matches!(
        secret_rpc_err,
        GatewayError::InvalidArgument(_) | GatewayError::Unauthorized(_)
    ));

    verify_reuse_probe_and_route_inference(client, mock).await
}

async fn verify_reuse_probe_and_route_inference(
    client: &OMachineClient,
    mock: &MockLlmServer,
) -> TestResult {
    let reuse_report = client
        .oracle()
        .probe(&OracleProbeRequest {
            model: "mock-chat-1".to_owned(),
            timeout_ms: Some(5_000),
            draft_provider: Some(DraftProviderProbe {
                protocol: WireProtocol::OpenAiChat,
                base_url: mock.base_url.clone(),
                api_key: FieldPatch::Unchanged,
                reuse_secrets_from_provider: Some("cloudmock".to_owned()),
                headers: BTreeMap::new(),
                secret_headers: BTreeMap::new(),
            }),
        })
        .await?;
    assert!(reuse_report.reply_preview.contains("pong-from-mock"));
    let reqs = mock.requests();
    let last_req = reqs
        .last()
        .ok_or("mock server did not record reuse probe request")?
        .to_ascii_lowercase();
    assert!(last_req.contains("authorization: bearer sk-managed-999"));
    assert!(last_req.contains("x-secret-token: sh-top-secret-42"));

    let route_res = client
        .oracle()
        .put_route(&RoutePutRequest {
            alias: "smart".to_owned(),
            targets: vec![RouteTarget::new("cloudmock", "mock-chat-1")],
        })
        .await?;
    assert!(route_res.created);

    let saved_probe = client
        .oracle()
        .probe(&OracleProbeRequest {
            model: "smart".to_owned(),
            timeout_ms: Some(5_000),
            draft_provider: None,
        })
        .await?;
    assert_eq!(saved_probe.provider, "cloudmock");
    assert_eq!(saved_probe.model, "mock-chat-1");

    let _ = client
        .config()
        .patch(&RuntimeConfigPatch {
            default_model: Some("smart".to_owned()),
            ..Default::default()
        })
        .await?;
    let gen_res = client
        .inference()
        .generate(&InferenceGenerateRequest {
            target: proto::InferenceTarget::model("smart", None),
            system: Vec::new(),
            parts: vec![Part::text("ping")],
            max_tokens: Some(16),
            temperature: None,
            extra: None,
        })
        .await?;
    assert_eq!(gen_res.text, "pong-from-mock");
    Ok(())
}

async fn verify_security_rejections(client: &OMachineClient, mock_url: &str) -> TestResult {
    for bad_id in ["bad/id", "bad__id", "has space", ""] {
        let Err(err) = client
            .oracle()
            .put_provider(&ProviderPutRequest {
                id: bad_id.to_owned(),
                protocol: WireProtocol::OpenAiChat,
                base_url: mock_url.to_owned(),
                api_key: FieldPatch::Unchanged,
                headers: None,
                secret_headers: None,
                models: None,
                enabled: None,
            })
            .await
        else {
            return Err(format!("expected invalid provider id '{bad_id}' rejection").into());
        };
        assert!(matches!(err, GatewayError::InvalidArgument(_)));
    }
    for (id, url, headers) in [
        ("badurl", "file:///etc/passwd", None),
        (
            "badhdr",
            mock_url,
            Some(BTreeMap::from([("Host".to_owned(), "evil.com".to_owned())])),
        ),
        (
            "badcrlf",
            mock_url,
            Some(BTreeMap::from([(
                "X-Test".to_owned(),
                "ok\r\nX-Injected: 1".to_owned(),
            )])),
        ),
    ] {
        let Err(err) = client
            .oracle()
            .put_provider(&ProviderPutRequest {
                id: id.to_owned(),
                protocol: WireProtocol::OpenAiChat,
                base_url: url.to_owned(),
                api_key: FieldPatch::Unchanged,
                headers,
                secret_headers: None,
                models: None,
                enabled: None,
            })
            .await
        else {
            return Err(format!("expected invalid provider config '{id}' rejection").into());
        };
        assert!(matches!(err, GatewayError::InvalidArgument(_)));
    }
    Ok(())
}

async fn verify_restart_recovery_and_tombstone_reset(client: &OMachineClient) -> TestResult {
    let providers = client.oracle().providers().await?;
    let cloud = providers
        .iter()
        .find(|p| p.id == "cloudmock")
        .ok_or("managed provider 'cloudmock' missing after restart")?;
    assert!(cloud.enabled && cloud.has_api_key);
    assert_eq!(cloud.secret_header_keys, vec!["X-Secret-Token".to_owned()]);

    let post_restart_probe = client
        .oracle()
        .probe(&OracleProbeRequest {
            model: "smart".to_owned(),
            timeout_ms: Some(5_000),
            draft_provider: None,
        })
        .await?;
    assert!(post_restart_probe.reply_preview.contains("pong-from-mock"));

    let del_boot = client.oracle().delete_provider("bootmock").await?;
    assert!(del_boot.removed && del_boot.disabled_bootstrap);
    let boot_after_del = client.oracle().provider("bootmock").await?;
    assert!(!boot_after_del.summary.enabled && boot_after_del.summary.overridden);
    assert!(
        client
            .runtime()
            .models()
            .await?
            .models
            .iter()
            .all(|m| m.vendor != "bootmock")
    );

    let reset_boot = client.oracle().reset_provider("bootmock").await?;
    assert!(reset_boot.cleared_override);
    let restored = reset_boot
        .provider
        .ok_or("expected bootstrap provider restored on reset")?;
    assert!(restored.summary.enabled && !restored.summary.overridden);

    let del_managed = client.oracle().delete_provider("cloudmock").await?;
    assert!(del_managed.removed && !del_managed.disabled_bootstrap);
    assert!(
        client
            .oracle()
            .providers()
            .await?
            .iter()
            .all(|p| p.id != "cloudmock")
    );

    let cat_providers = client.oracle().catalog_providers(Some("openai")).await?;
    assert!(cat_providers.iter().any(|p| p.id == "openai"));
    let cat_models = client
        .oracle()
        .catalog_models("openai", None, false)
        .await?;
    assert_ne!(cat_models, Vec::new());
    Ok(())
}
