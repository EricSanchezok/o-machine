// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_homie_desktop::oauth::OAuthLoopbackRegistry;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;

use crate::TestResult;

fn parse_loopback_port(redirect_uri: &str) -> TestResult<u16> {
    let rest = redirect_uri
        .strip_prefix("http://127.0.0.1:")
        .ok_or("redirect_uri missing loopback prefix")?;
    let port_str = rest
        .strip_suffix("/callback")
        .ok_or("redirect_uri missing /callback suffix")?;
    Ok(port_str.parse::<u16>()?)
}

async fn send_raw_http_with_host(port: u16, request_line: &str, host: &str) -> TestResult<String> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await?;
    let req = format!("{request_line}\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).await?;
    stream.flush().await?;
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

async fn send_raw_http(port: u16, request_line: &str) -> TestResult<String> {
    send_raw_http_with_host(port, request_line, &format!("127.0.0.1:{port}")).await
}

#[tokio::test]
async fn loopback_ignores_favicon_and_captures_callback() -> TestResult {
    let registry = OAuthLoopbackRegistry::default();
    let started = registry
        .start()
        .await
        .map_err(|err| format!("start failed: {}", err.message))?;
    let port = parse_loopback_port(&started.redirect_uri)?;

    // Browser noise such as `/favicon.ico` and look-alike paths like `/callback_evil` must not
    // terminate or hijack the flow.
    let favicon_resp = send_raw_http(port, "GET /favicon.ico HTTP/1.1").await?;
    assert!(
        favicon_resp.starts_with("HTTP/1.1 204 No Content"),
        "unexpected favicon response: {favicon_resp}"
    );
    let spoof_resp = send_raw_http(port, "GET /callback_evil?code=bad HTTP/1.1").await?;
    assert!(
        spoof_resp.starts_with("HTTP/1.1 204 No Content"),
        "unexpected spoof path response: {spoof_resp}"
    );

    // Real OAuth redirect captures the full callback URL and returns a friendly HTML page.
    let wait_task = {
        let flow_id = started.flow_id.clone();
        async move { registry.wait(&flow_id).await }
    };
    let send_task = async move {
        send_raw_http(port, "GET /callback?code=pkce_abc&state=st_xyz HTTP/1.1").await
    };

    let (wait_res, http_res) = tokio::join!(wait_task, send_task);
    let http_resp = http_res?;
    assert!(
        http_resp.starts_with("HTTP/1.1 200 OK"),
        "unexpected callback response: {http_resp}"
    );
    assert!(http_resp.contains("授权已完成"));

    let callback = wait_res.map_err(|err| format!("wait failed: {}", err.message))?;
    assert_eq!(
        callback.callback_url,
        format!("http://127.0.0.1:{port}/callback?code=pkce_abc&state=st_xyz")
    );
    Ok(())
}

#[tokio::test]
async fn loopback_cancel_stops_pending_flow() -> TestResult {
    let registry = OAuthLoopbackRegistry::default();
    let started = registry
        .start()
        .await
        .map_err(|err| format!("start failed: {}", err.message))?;
    let flow_id = started.flow_id.clone();

    let wait_fut = registry.wait(&flow_id);
    let cancel_fut = async {
        tokio::task::yield_now().await;
        registry.cancel(&flow_id);
    };
    let (res, ()) = tokio::join!(wait_fut, cancel_fut);

    let err = match res {
        Ok(cb) => return Err(format!("expected cancellation, got {}", cb.callback_url).into()),
        Err(err) => err,
    };
    assert_eq!(err.code, "cancelled");
    Ok(())
}

#[tokio::test]
async fn loopback_cancel_all_stops_all_pending_flows() -> TestResult {
    let registry = OAuthLoopbackRegistry::default();
    let f1 = registry
        .start()
        .await
        .map_err(|err| format!("start 1 failed: {}", err.message))?;
    let f2 = registry
        .start()
        .await
        .map_err(|err| format!("start 2 failed: {}", err.message))?;

    let w1 = registry.wait(&f1.flow_id);
    let w2 = registry.wait(&f2.flow_id);
    let cancel_fut = async {
        tokio::task::yield_now().await;
        registry.cancel_all();
    };
    let (r1, r2, ()) = tokio::join!(w1, w2, cancel_fut);

    assert_eq!(r1.err().map(|e| e.code), Some("cancelled".to_owned()));
    assert_eq!(r2.err().map(|e| e.code), Some("cancelled".to_owned()));
    Ok(())
}

#[tokio::test]
async fn loopback_rejects_foreign_host_header_and_renders_error_html_on_oauth_error() -> TestResult
{
    let registry = OAuthLoopbackRegistry::default();
    let started = registry
        .start()
        .await
        .map_err(|err| format!("start failed: {}", err.message))?;
    let port = parse_loopback_port(&started.redirect_uri)?;

    // DNS-rebinding attempt with non-loopback Host must receive 403 without terminating the flow.
    let foreign_resp = send_raw_http_with_host(
        port,
        "GET /callback?code=hijacked HTTP/1.1",
        &format!("evil.example.com:{port}"),
    )
    .await?;
    assert!(
        foreign_resp.starts_with("HTTP/1.1 403 Forbidden"),
        "expected 403 for foreign Host header, got: {foreign_resp}"
    );

    // OAuth error callback must render the error completion page while still forwarding the URL.
    let wait_task = {
        let flow_id = started.flow_id.clone();
        async move { registry.wait(&flow_id).await }
    };
    let send_task = async move {
        send_raw_http(
            port,
            "GET /callback?error=access_denied&state=st_err HTTP/1.1",
        )
        .await
    };
    let (wait_res, http_res) = tokio::join!(wait_task, send_task);
    let http_resp = http_res?;
    assert!(http_resp.starts_with("HTTP/1.1 200 OK"));
    assert!(http_resp.contains("授权未完成"));
    assert!(!http_resp.contains("授权已完成"));

    let cb = wait_res.map_err(|err| format!("wait failed: {}", err.message))?;
    assert!(cb.callback_url.contains("error=access_denied"));
    Ok(())
}

#[tokio::test]
async fn loopback_enforces_concurrent_flow_limit() -> TestResult {
    let registry = OAuthLoopbackRegistry::default();
    for _ in 0..16 {
        let _ = registry
            .start()
            .await
            .map_err(|err| format!("unexpected start failure: {}", err.message))?;
    }
    let overflow = registry
        .start()
        .await
        .err()
        .ok_or("expected 17th concurrent loopback flow to fail")?;
    assert_eq!(overflow.code, "limit_exceeded");
    registry.cancel_all();
    Ok(())
}
