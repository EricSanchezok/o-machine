// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A connection failure and a lost reply have different replay semantics.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use gateway::{BlobUploadReceipt, ClientConfig, GatewayError, OMachineClient};
use proto::event::BlobData;
use proto::{
    BlobId, ExtensionId, ExtensionInstallRequest, ExtensionInstallResult, ExtensionInstallSource,
    ExtensionManagement, ExtensionPermissions, ExtensionSummary,
};
use serde_json::json;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;

use crate::TestResult;
use crate::harness::timeout_op;

async fn respond(socket: TcpStream, writes: &AtomicUsize) -> std::io::Result<()> {
    let mut reader = BufReader::new(socket);
    let mut header = String::new();
    while !header.ends_with("\r\n\r\n") {
        if reader.read_line(&mut header).await? == 0 {
            return Ok(());
        }
    }
    let body = if header.starts_with("POST ") {
        let length = header
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .and_then(|(_, value)| value.trim().parse::<usize>().ok())
            .ok_or_else(|| std::io::Error::other("missing request length"))?;
        reader.read_exact(&mut vec![0; length]).await?;
        if writes.fetch_add(1, Ordering::SeqCst) == 0 {
            // Commit the mutation, then lose the reply mid-body.
            return reader
                .get_mut()
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{")
                .await;
        }
        r#"{"ok":true}"#
    } else {
        r#"{"status":"ok"}"#
    };
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    reader.get_mut().write_all(response.as_bytes()).await
}

async fn start_endpoint(
    writes: Arc<AtomicUsize>,
    servers: &mut JoinSet<std::io::Result<()>>,
) -> std::io::Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    servers.spawn(async move {
        loop {
            let (socket, _) = listener.accept().await?;
            respond(socket, &writes).await?;
        }
    });
    Ok(format!("http://{address}"))
}

#[tokio::test]
async fn lost_reply_never_replays_a_control_mutation() -> TestResult {
    let mut servers = JoinSet::new();
    let writes = Arc::new(AtomicUsize::new(0));
    let first = start_endpoint(writes.clone(), &mut servers).await?;
    let second = start_endpoint(writes.clone(), &mut servers).await?;
    let client = OMachineClient::new(ClientConfig::with_endpoints(vec![first, second], "test"))?;
    let result = timeout_op(
        "control reply",
        client.control("sample.increment", json!({})),
    )
    .await?;
    assert_eq!(writes.load(Ordering::SeqCst), 1);
    let err = result.err().ok_or("expected ambiguous outcome")?;
    assert!(matches!(err, GatewayError::OutcomeUnknown(_)), "{err}");
    assert!(!err.is_retryable());
    Ok(())
}

#[tokio::test]
async fn refused_connection_can_fail_over_before_submission() -> TestResult {
    let mut servers = JoinSet::new();
    let writes = Arc::new(AtomicUsize::new(1));
    let second = start_endpoint(writes.clone(), &mut servers).await?;
    let first = "http://127.0.0.1:1".to_owned();
    let client = OMachineClient::new(ClientConfig::with_endpoints(vec![first, second], "test"))?;
    timeout_op(
        "control failover",
        client.control("sample.increment", json!({})),
    )
    .await??;
    assert_eq!(writes.load(Ordering::SeqCst), 2);
    Ok(())
}

#[tokio::test]
async fn a_refused_request_and_an_oversized_response_have_different_outcomes() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let client = OMachineClient::new(ClientConfig::new(
        format!("http://{}", listener.local_addr()?),
        "fixture",
    ))?;
    let server = tokio::spawn(async move {
        for reply in [
            "413 Content Too Large\r\nContent-Length: 0",
            "200 OK\r\nContent-Length: 67108865",
        ] {
            let mut input = BufReader::new(listener.accept().await?.0);
            let mut header = String::new();
            while !header.ends_with("\r\n\r\n") {
                if input.read_line(&mut header).await? == 0 {
                    return Err(std::io::ErrorKind::UnexpectedEof.into());
                }
            }
            input
                .get_mut()
                .write_all(format!("HTTP/1.1 {reply}\r\nConnection: close\r\n\r\n").as_bytes())
                .await?;
        }
        Ok::<_, std::io::Error>(())
    });
    let refused = client.control("sample.increment", json!({})).await;
    assert!(matches!(refused, Err(GatewayError::PayloadTooLarge { .. })));
    let oversized = client.control("sample.increment", json!({})).await;
    assert!(matches!(oversized, Err(GatewayError::OutcomeUnknown(_))));
    server.await??;
    Ok(())
}

fn spawn_delayed_post_server(
    listener: TcpListener,
    request_count: usize,
    delay: Duration,
    install_reply: String,
    upload_receipt: String,
) -> tokio::task::JoinHandle<std::io::Result<()>> {
    tokio::spawn(async move {
        let mut handlers = JoinSet::new();
        for _ in 0..request_count {
            let (socket, _) = listener.accept().await?;
            let install_reply = install_reply.clone();
            let upload_receipt = upload_receipt.clone();
            handlers.spawn(async move {
                let mut reader = BufReader::new(socket);
                let mut header = String::new();
                while !header.ends_with("\r\n\r\n") {
                    if reader.read_line(&mut header).await? == 0 {
                        return Ok::<_, std::io::Error>(());
                    }
                }
                let length = header
                    .lines()
                    .filter_map(|line| line.split_once(':'))
                    .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                    .and_then(|(_, value)| value.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                let mut body = vec![0_u8; length];
                reader.read_exact(&mut body).await?;

                tokio::time::sleep(delay).await;

                let response_body = if header.starts_with("POST /v1/blobs") {
                    upload_receipt
                } else {
                    install_reply
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response_body}",
                    response_body.len()
                );
                let _ = reader.get_mut().write_all(response.as_bytes()).await;
                Ok(())
            });
        }
        while let Some(res) = handlers.join_next().await {
            res.map_err(std::io::Error::other)??;
        }
        Ok(())
    })
}

#[tokio::test]
async fn ext_install_and_large_upload_outlive_default_request_timeout() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mut cfg = ClientConfig::new(format!("http://{}", listener.local_addr()?), "fixture");
    cfg.request_timeout = Duration::from_millis(200);
    let client = OMachineClient::new(cfg)?;

    let ext_id = ExtensionId::new("slow-ext")?;
    let install_reply = serde_json::to_string(&json!({
        "ok": true,
        "payload": ExtensionInstallResult {
            extension: ExtensionSummary {
                id: ext_id.clone(),
                package: None,
                name: Some("Slow Extension".to_owned()),
                description: None,
                version: Some("0.1.0".to_owned()),
                platform: None,
                api_level: Some(1),
                connected: true,
                epoch: Some(1),
                last_seen_at: None,
                control_namespaces: Vec::new(),
                interfaces: Vec::new(),
                signal_contracts: Vec::new(),
                provides: Vec::new(),
                requires: Vec::new(),
                permissions: ExtensionPermissions::minimal(ext_id),
                management: ExtensionManagement::External {
                    persisted: false,
                    token_ids: Vec::new(),
                },
            },
            replaced: false,
        },
    }))?;

    let upload_bytes = vec![0x5a_u8; 64 * 1024];
    let upload_id = BlobId::from_content(&upload_bytes);
    let upload_receipt = serde_json::to_string(&BlobUploadReceipt {
        id: upload_id.clone(),
        mime: "application/gzip".to_owned(),
        name: Some("bundle.tar.gz".to_owned()),
        size_bytes: upload_bytes.len() as u64,
    })?;

    // Deliberately exceed `ClientConfig.request_timeout` (200ms) before sending headers.
    let server = spawn_delayed_post_server(
        listener,
        3,
        Duration::from_millis(450),
        install_reply,
        upload_receipt,
    );

    // 1. Ordinary Control RPCs still enforce `ClientConfig.request_timeout` (200ms).
    let ordinary = client.control("status", json!({})).await;
    assert!(
        matches!(ordinary, Err(GatewayError::OutcomeUnknown(_))),
        "expected ordinary control call to time out at 200ms, got {ordinary:?}"
    );

    // 2. `ExtensionsApi::install` applies the extended 360s server-fetch timeout budget.
    let installed = timeout_op(
        "long ext.install",
        client.extensions().install(&ExtensionInstallRequest {
            source: ExtensionInstallSource::Url {
                url: "https://example.invalid/slow-ext.tar.gz".to_owned(),
                expected_archive_sha256: "a".repeat(64),
            },
            id: None,
            expected_manifest_sha256: None,
            approve_permissions: false,
            allow_unsigned: true,
            allow_downgrade: false,
            allow_missing_deps: false,
            replace_package: false,
            skip_data_snapshot: false,
            force: false,
            key_id: None,
            signature: None,
            enable: true,
            replace: false,
        }),
    )
    .await??;
    assert_eq!(installed.extension.id.as_str(), "slow-ext");

    // 3. Large blob uploads honor the size-derived transfer budget on `req.send()`.
    let receipt = timeout_op(
        "large blob upload",
        client.blobs().upload(BlobData::new(
            "application/gzip",
            Some("bundle.tar.gz".to_owned()),
            upload_bytes,
        )),
    )
    .await??;
    assert_eq!(receipt.id, upload_id);

    server.await??;
    Ok(())
}
