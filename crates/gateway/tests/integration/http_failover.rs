// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A connection failure and a lost reply have different replay semantics.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use gateway::{ClientConfig, GatewayError, OMachineClient};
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
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let first = format!("http://{}", listener.local_addr()?);
    drop(listener);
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
