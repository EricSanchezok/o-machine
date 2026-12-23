// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Offline end-to-end integration tests for the Iroh QUIC transport (`iroh://`) using a local
//! loopback `iroh-relay` server (zero internet access, zero TLS verification bypasses).

use std::net::{Ipv4Addr, TcpListener as StdTcpListener};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bytes::Bytes;
use gateway::{
    ClientConfig, ConnectionTransport, GatewayError, GatewayServer, IROH_ALPN, IrohRelayMode,
    OMachineClient, PairOptions, RateLimitConfig, ServerConfig, build_iroh_relay_mode,
    format_iroh_endpoint_uri, parse_ip_net,
};
use iroh::SecretKey;
use iroh::endpoint::presets;
use iroh_relay::server::{
    RelayConfig as RelayServerConfig, RelayUrls, Server as RelayServer,
    ServerConfig as RelayHostConfig,
};
use kernel::gateway::{PairingPolicy, TokenPolicy};
use kernel::oracle::Oracle;
use kernel::{Kernel, KernelConfig};
use proto::event::{BlobData, EventKind, Part, Priority, Source, StreamFrame};
use proto::pairing::PairingTicket;
use proto::signal::SignalFilter;
use proto::wire::{DataServerFrame, ExtensionRegistration, SignalServerFrame};
use proto::{ExtensionId, ExtensionPermissions, MachineId, SourceId, UpcallKind};
use serde_json::json;
use storage::StorageBundle;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use crate::TestResult;
use crate::harness::{
    ScriptedOracle, ScriptedStep, TOKEN_DATA, TOKEN_EXTENSION, TOKEN_FULL, call_turn, text_turn,
    timeout_op,
};

struct OfflineRelay {
    url: String,
    _server: RelayServer,
}

impl OfflineRelay {
    async fn start() -> Result<Self, Box<dyn std::error::Error>> {
        let listener = StdTcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let addr = listener.local_addr()?;
        let url = format!("http://{addr}");
        let mut relay = RelayServerConfig::from_http_listener(listener)?;
        relay.key_cache_capacity = Some(256);
        relay.relay_urls = Some(RelayUrls::new([url.parse()?])?);

        let mut cfg = RelayHostConfig::default();
        cfg.relay = Some(relay);
        let server = RelayServer::spawn(cfg).await?;
        Ok(Self {
            url,
            _server: server,
        })
    }
}

struct IrohGatewayRig {
    kernel: Arc<Kernel>,
    oracle: Arc<ScriptedOracle>,
    machine_id: MachineId,
    relay_url: String,
    iroh_uri: String,
    server: Option<GatewayServer>,
    task: Option<JoinHandle<gateway::Result<()>>>,
    kernel_task: Option<JoinHandle<()>>,
    _relay: OfflineRelay,
}

impl IrohGatewayRig {
    async fn start() -> Result<Self, Box<dyn std::error::Error>> {
        Self::start_with_config(ServerConfig::default()).await
    }

    async fn start_with_config(
        server_config: ServerConfig,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let relay = OfflineRelay::start().await?;
        let relay_url = relay.url.clone();

        let oracle = Arc::new(ScriptedOracle::default());
        let deps =
            StorageBundle::in_memory().into_kernel_deps(Arc::clone(&oracle) as Arc<dyn Oracle>);
        let kcfg = KernelConfig {
            default_model: "foreground".to_owned(),
            bot_model: Some("foreground".to_owned()),
            utility_model: Some("foreground".to_owned()),
            metrics_sample_interval: Duration::ZERO,
            blob_sweep_interval: Duration::ZERO,
            ..KernelConfig::default()
        };
        let kernel = Arc::new(Kernel::new(kcfg, deps));

        let gw = kernel.gateway();
        gw.set_memory_token(
            TOKEN_DATA,
            TokenPolicy::data_only(SourceId::new("cli:iroh-alice")?).with_label("Iroh Alice"),
        )?;
        let mut ext_perms = ExtensionPermissions::minimal(ExtensionId::new("iroh-node")?);
        ext_perms.upcalls.insert(UpcallKind::Capability);
        gw.set_memory_token(TOKEN_EXTENSION, TokenPolicy::extension(ext_perms))?;
        gw.set_memory_token(TOKEN_FULL, TokenPolicy::full(SourceId::new("ops:iroh")?))?;

        let relay_mode =
            build_iroh_relay_mode(IrohRelayMode::Custom, std::slice::from_ref(&relay_url))?;
        let endpoint = iroh::Endpoint::builder(presets::Minimal)
            .secret_key(SecretKey::generate())
            .alpns(vec![IROH_ALPN.to_vec()])
            .relay_mode(relay_mode)
            .bind()
            .await?;
        timeout_op("iroh server online", endpoint.online()).await?;
        let iroh_uri = format_iroh_endpoint_uri(&endpoint.id(), std::slice::from_ref(&relay_url))?;

        let machine_id = gw
            .init_ephemeral_identity(
                Some("Iroh Test O-Machine".to_owned()),
                Some("iroh.test".to_owned()),
                vec![iroh_uri.clone()],
            )
            .await?;

        let kernel_runner = Arc::clone(&kernel);
        let kernel_task = tokio::spawn(async move {
            let _ = kernel_runner.run().await;
        });

        let server = GatewayServer::new(Arc::clone(&kernel), server_config);
        let serve_handle = server.clone();
        let task = tokio::spawn(async move { serve_handle.serve_iroh(endpoint).await });

        Ok(Self {
            kernel,
            oracle,
            machine_id,
            relay_url,
            iroh_uri,
            server: Some(server),
            task: Some(task),
            kernel_task: Some(kernel_task),
            _relay: relay,
        })
    }

    fn client(&self, token: &str) -> Result<OMachineClient, Box<dyn std::error::Error>> {
        self.client_with_endpoints(vec![self.iroh_uri.clone()], token)
    }

    fn client_with_endpoints(
        &self,
        endpoints: Vec<String>,
        token: &str,
    ) -> Result<OMachineClient, Box<dyn std::error::Error>> {
        let mut cfg = ClientConfig::with_endpoints(endpoints, token);
        cfg.expected_machine_id = Some(self.machine_id.clone());
        cfg.iroh_relay_mode = IrohRelayMode::Custom;
        cfg.iroh_relay_urls = vec![self.relay_url.clone()];
        Ok(OMachineClient::new(cfg)?)
    }

    async fn shutdown(mut self) -> TestResult {
        if let Some(server) = self.server.take() {
            server.shutdown();
        }
        if let Some(task) = self.task.take() {
            timeout_op("iroh server shutdown", task).await???;
        }
        self.kernel.shutdown();
        if let Some(kernel_task) = self.kernel_task.take() {
            kernel_task.abort();
        }
        Ok(())
    }
}

impl Drop for IrohGatewayRig {
    fn drop(&mut self) {
        if let Some(server) = self.server.take() {
            server.shutdown();
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
        self.kernel.shutdown();
        if let Some(kernel_task) = self.kernel_task.take() {
            kernel_task.abort();
        }
    }
}

#[tokio::test]
async fn iroh_pairing_control_and_blob_streaming_roundtrip() -> TestResult {
    let rig = IrohGatewayRig::start().await?;

    // Mint a single-use pairing ticket advertising strictly the server's `iroh://` endpoint.
    let (_summary, ticket) = rig
        .kernel
        .gateway()
        .create_pairing_ticket(
            PairingPolicy::full_peer(),
            None,
            None,
            Some(vec![rig.iroh_uri.clone()]),
        )
        .await?;
    let uri = ticket.to_uri()?;

    // Redeem with `allow_insecure_http = false`: `iroh://` is E2EE and never requires opt-in.
    let paired = OMachineClient::pair_from_uri(
        &uri,
        PairOptions {
            device_label: Some("Iroh Laptop".to_owned()),
            device_kind: Some("cli".to_owned()),
            source_id: None,
            allow_insecure_http: false,
            iroh_relay_mode: IrohRelayMode::Custom,
            iroh_relay_urls: vec![rig.relay_url.clone()],
        },
    )
    .await?;

    assert_eq!(paired.machine_id, rig.machine_id);
    assert_eq!(paired.client.active_endpoint(), rig.iroh_uri);
    assert!(matches!(
        paired.client.active_transport(),
        Some(ConnectionTransport::IrohDirect | ConnectionTransport::IrohRelayed)
    ));

    // Control Plane RPC over Iroh.
    let health = paired.client.healthz().await?;
    assert_eq!(health.status, "ok");
    assert_eq!(health.machine_id.as_ref(), Some(&rig.machine_id));

    let status = paired.client.status().await?;
    assert!(status.active_sources.len() <= 64);

    // Streaming Blob upload with progress, HEAD, full GET, and RFC 9110 Range GET over Iroh.
    let payload: Vec<u8> = (0..(192 * 1024))
        .map(|i| u8::try_from(i % 251).unwrap_or(0))
        .collect();
    let expected_len = u64::try_from(payload.len())?;
    let progress_calls = Arc::new(AtomicU64::new(0));
    let last_sent = Arc::new(AtomicU64::new(0));
    let calls_cb = Arc::clone(&progress_calls);
    let sent_cb = Arc::clone(&last_sent);

    let receipt = paired
        .client
        .blobs()
        .upload_with_progress(
            BlobData::new(
                "application/octet-stream",
                Some("sample-iroh.bin".to_owned()),
                Bytes::from(payload.clone()),
            ),
            move |sent, total| {
                assert_eq!(total, expected_len);
                calls_cb.fetch_add(1, Ordering::AcqRel);
                sent_cb.store(sent, Ordering::Release);
            },
        )
        .await?;
    assert_eq!(receipt.size_bytes, expected_len);
    assert!(progress_calls.load(Ordering::Acquire) >= 3);
    assert_eq!(last_sent.load(Ordering::Acquire), expected_len);

    let meta = paired.client.blobs().head(&receipt.id).await?;
    assert_eq!(meta.size_bytes, expected_len);
    assert_eq!(meta.name.as_deref(), Some("sample-iroh.bin"));

    let downloaded = paired.client.blobs().download(&receipt.id).await?;
    assert_eq!(downloaded.bytes.as_ref(), payload.as_slice());

    let (slice, total) = paired
        .client
        .blobs()
        .download_range(&receipt.id, 100, 199)
        .await?;
    assert_eq!(total, expected_len);
    assert_eq!(slice.as_ref(), &payload[100..=199]);

    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(640, 240).write_to(&mut png, image::ImageFormat::Png)?;
    let blobs = paired.client.blobs();
    let photo = blobs
        .upload(BlobData::new("image/png", None, png.into_inner()))
        .await?;
    assert!(blobs.inspect(&photo.id).await?.supports_previews);
    let thumbnail = blobs
        .download_preview(&photo.id, gateway::protocol::BlobPreview::Thumbnail)
        .await?
        .ok_or("missing thumbnail over Iroh")?;
    let decoded = image::load_from_memory(&thumbnail.bytes)?;
    assert_eq!((decoded.width(), decoded.height()), (384, 144));

    rig.shutdown().await
}

#[tokio::test]
async fn iroh_pairing_rejects_machine_id_mismatch_before_redeem() -> TestResult {
    let rig = IrohGatewayRig::start().await?;
    let (_summary, mut ticket) = rig
        .kernel
        .gateway()
        .create_pairing_ticket(
            PairingPolicy::full_peer(),
            None,
            None,
            Some(vec![rig.iroh_uri.clone()]),
        )
        .await?;
    // Tamper pinned MachineId to a different valid `om1_<52-base32>` KERI identifier.
    let bogus_mid = MachineId::new("om1_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")?;
    assert_ne!(bogus_mid, rig.machine_id);
    ticket = PairingTicket {
        machine_id: bogus_mid,
        ..ticket
    };

    let err = OMachineClient::pair(
        &ticket,
        PairOptions {
            iroh_relay_mode: IrohRelayMode::Custom,
            iroh_relay_urls: vec![rig.relay_url.clone()],
            ..PairOptions::default()
        },
    )
    .await
    .err()
    .ok_or("expected MachineId mismatch failure")?;
    assert!(
        matches!(err, GatewayError::IdentityMismatch { .. }),
        "expected IdentityMismatch, got {err:?}"
    );

    rig.shutdown().await
}

#[tokio::test]
async fn iroh_all_three_websocket_planes_operate_end_to_end() -> TestResult {
    let rig = IrohGatewayRig::start().await?;

    // 1. Signal Plane (`WS /v1/signal`) over Iroh.
    let full_client = rig.client(TOKEN_FULL)?;
    assert_eq!(full_client.active_transport(), None);
    let mut signal_conn = full_client.connect_signals(SignalFilter::all()).await?;

    // 2. Data Plane (`WS /v1/data`) over Iroh with streaming chunks + persisted reply event.
    rig.oracle.push(ScriptedStep::streaming(
        vec!["hello ", "over iroh"],
        call_turn(
            "send-iroh-1",
            "send",
            json!({
                "target": "cli:iroh-alice",
                "text": "hello over iroh"
            }),
        ),
    ));
    rig.oracle.push(ScriptedStep::turn(text_turn("done")));
    let data_client = rig.client(TOKEN_DATA)?;
    let mut data_conn = data_client.connect_data("cli").await?;
    data_conn
        .send("idem-iroh-1", vec![Part::text("ping")], Priority::Normal)
        .await?;

    let mut saw_ack = false;
    let mut saw_stream_text = String::new();
    let mut saw_assistant_reply = None;
    let mut saw_end = false;
    while !saw_end {
        let frame = timeout_op("iroh data frame", data_conn.recv())
            .await?
            .ok_or("data stream closed early")??;
        match frame {
            DataServerFrame::Ack { .. } => saw_ack = true,
            DataServerFrame::Stream {
                frame: StreamFrame::Text { text },
                ..
            } => saw_stream_text.push_str(&text),
            DataServerFrame::Stream {
                frame: StreamFrame::End { .. },
                ..
            } => saw_end = true,
            DataServerFrame::Event { event } => {
                if let EventKind::Assistant(turn) = &event.kind {
                    saw_assistant_reply = turn
                        .parts
                        .first()
                        .and_then(Part::as_text)
                        .map(str::to_owned);
                }
            }
            _ => {}
        }
    }
    assert!(saw_ack, "expected DataServerFrame::Ack over Iroh");
    assert_eq!(saw_stream_text, "hello over iroh");
    assert_eq!(saw_assistant_reply.as_deref(), Some("hello over iroh"));

    // Verify Signal Plane observed live kernel activity over Iroh.
    let sig_frame = timeout_op("iroh signal frame", signal_conn.recv())
        .await?
        .ok_or("signal stream closed early")??;
    assert!(matches!(sig_frame, SignalServerFrame::Signal { .. }));

    // 3. Extension Plane (`WS /v1/extension`) over Iroh.
    let ext_client = rig.client(TOKEN_EXTENSION)?;
    let node_source = Source::new(SourceId::new("ext:iroh-node")?, "extension");
    let reg = ExtensionRegistration::new(node_source);
    let ext_conn = ext_client.connect_extension(reg).await?;
    assert!(ext_conn.epoch() >= 1);

    ext_conn.close().await;
    data_conn.close().await;
    signal_conn.close().await;
    rig.shutdown().await
}

#[tokio::test]
async fn iroh_happy_eyeballs_fails_over_from_unreachable_tcp_endpoint() -> TestResult {
    let rig = IrohGatewayRig::start().await?;

    // Reserve and immediately drop a loopback TCP port so the first candidate refuses connections.
    let dead_listener = TcpListener::bind("127.0.0.1:0").await?;
    let dead_addr = dead_listener.local_addr()?;
    drop(dead_listener);
    let dead_url = format!("http://{dead_addr}");

    let client = rig.client_with_endpoints(vec![dead_url, rig.iroh_uri.clone()], TOKEN_FULL)?;
    let status = client.status().await?;
    assert!(status.active_sources.len() <= 64);
    assert_eq!(client.active_endpoint(), rig.iroh_uri);

    rig.shutdown().await
}

#[tokio::test]
async fn iroh_per_peer_rate_limit_isolates_peers_and_ignores_xff() -> TestResult {
    let cfg = ServerConfig {
        trusted_proxies: vec![parse_ip_net("fd6f::/16")?],
        rate_limit: RateLimitConfig {
            enabled: true,
            identity_per_min: 2,
            ..RateLimitConfig::default()
        },
        ..ServerConfig::default()
    };
    let rig = IrohGatewayRig::start_with_config(cfg).await?;

    let endpoint = iroh::Endpoint::builder(presets::Minimal)
        .relay_mode(build_iroh_relay_mode(
            IrohRelayMode::Custom,
            std::slice::from_ref(&rig.relay_url),
        )?)
        .bind()
        .await?;
    let server_id = proto::IrohEndpointUri::parse(&rig.iroh_uri)?
        .endpoint_id
        .parse()?;
    let address = iroh::EndpointAddr::new(server_id).with_relay_url(rig.relay_url.parse()?);
    let peer = timeout_op("Iroh peer", endpoint.connect(address, IROH_ALPN)).await??;
    for (suffix, status) in [(1, 200), (2, 200), (3, 429)] {
        let (mut send, mut recv) = peer.open_bi().await?;
        let request = format!(
            "GET /v1/identity HTTP/1.1\r\nHost: iroh.invalid\r\nX-Forwarded-For: 192.0.2.{suffix}\r\nConnection: close\r\n\r\n"
        );
        send.write_all(request.as_bytes()).await?;
        let response = timeout_op("identity response", recv.read_to_end(64 * 1024)).await??;
        assert!(
            response.starts_with(format!("HTTP/1.1 {status} ").as_bytes()),
            "expected {status}"
        );
    }

    // A separate client instance uses a distinct Iroh EndpointId -> distinct ULA /64 bucket.
    let peer_b = rig.client(TOKEN_FULL)?;
    let snap = peer_b.identity().fetch(false).await?;
    assert_eq!(snap.machine_id, rig.machine_id);

    rig.shutdown().await
}

#[tokio::test]
async fn iroh_http_and_websocket_deadlines_include_stream_credit_wait() -> TestResult {
    let relay = OfflineRelay::start().await?;
    let server = iroh::Endpoint::builder(presets::Minimal)
        .alpns(vec![IROH_ALPN.to_vec()])
        .relay_mode(build_iroh_relay_mode(
            IrohRelayMode::Custom,
            std::slice::from_ref(&relay.url),
        )?)
        .transport_config(
            iroh::endpoint::QuicTransportConfig::builder()
                .max_concurrent_bidi_streams(0_u32.into())
                .build(),
        )
        .bind()
        .await?;
    timeout_op("relay ready", server.online()).await?;
    let uri = format_iroh_endpoint_uri(&server.id(), std::slice::from_ref(&relay.url))?;
    let mut config = ClientConfig::new(uri, TOKEN_DATA);
    config.iroh_relay_mode = IrohRelayMode::Custom;
    config.iroh_relay_urls = vec![relay.url.clone()];
    config.connect_timeout = Duration::from_secs(1);
    config.request_timeout = Duration::from_secs(1);
    let client = OMachineClient::new(config)?;
    let accept = async {
        let incoming = server.accept().await.ok_or("missing Iroh connection")?;
        Ok::<_, Box<dyn std::error::Error>>(incoming.await?)
    };
    let (peer, result) = tokio::time::timeout(Duration::from_secs(4), async {
        tokio::join!(accept, client.healthz())
    })
    .await?;
    let peer = peer?;
    assert!(peer.close_reason().is_none());
    assert!(matches!(result, Err(GatewayError::Connect(_))));
    let ws = tokio::time::timeout(Duration::from_secs(3), client.connect_data("cli")).await?;
    assert!(matches!(ws, Err(GatewayError::Timeout(_))));
    assert!(peer.close_reason().is_none());
    server.close().await;
    Ok(())
}
