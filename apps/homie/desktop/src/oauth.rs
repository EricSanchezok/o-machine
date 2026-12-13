// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Ephemeral single-use local `127.0.0.1` loopback HTTP callback listener for headless OAuth 2.1
//! PKCE flows (such as remote `oms-ext-mcp` servers requiring browser authorization).
//!
//! Binds an OS-assigned free loopback port (`127.0.0.1:0`), captures the single redirected
//! `/callback?...` request from the user's local browser, serves a clean completion page, and
//! closes the port immediately without ever exposing credentials outside loopback.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use o_machine_homie_core::contract::{OAuthLoopbackCallback, OAuthLoopbackStart};
use o_machine_homie_core::error::HomieErrorPayload;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

const LOOPBACK_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_HTTP_HEAD_BYTES: usize = 8192;
const MAX_CONCURRENT_FLOWS: usize = 16;

const SUCCESS_HTML: &str = "<!doctype html><html lang=\"zh-CN\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<title>Homie · 授权完成</title>\
<style>body{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;\
background:#faf8f4;color:#1e1914;font-family:-apple-system,BlinkMacSystemFont,'SF Pro Text','PingFang SC',sans-serif}\
.card{background:#fff;border:1px solid rgba(56,38,22,.09);border-radius:16px;padding:28px 34px;\
box-shadow:0 12px 32px rgba(38,24,12,.08);text-align:center;max-width:360px}\
h1{font-size:17px;margin:0 0 8px;font-weight:600}\
p{font-size:13px;color:#5d5348;margin:0;line-height:1.6}</style></head>\
<body><div class=\"card\"><h1>授权已完成</h1>\
<p>回调已安全回传至 Homie，现在可以关闭此浏览器标签页。</p></div></body></html>";

const ERROR_HTML: &str = "<!doctype html><html lang=\"zh-CN\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<title>Homie · 授权未完成</title>\
<style>body{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;\
background:#faf8f4;color:#1e1914;font-family:-apple-system,BlinkMacSystemFont,'SF Pro Text','PingFang SC',sans-serif}\
.card{background:#fff;border:1px solid rgba(180,52,52,.18);border-radius:16px;padding:28px 34px;\
box-shadow:0 12px 32px rgba(38,24,12,.08);text-align:center;max-width:360px}\
h1{font-size:17px;margin:0 0 8px;font-weight:600;color:#b43434}\
p{font-size:13px;color:#5d5348;margin:0;line-height:1.6}</style></head>\
<body><div class=\"card\"><h1>授权未完成</h1>\
<p>授权服务返回了错误或已取消，请返回 Homie 查看详情并重试。</p></div></body></html>";

struct PendingLoopbackFlow {
    cancel_tx: Option<oneshot::Sender<()>>,
    result_rx: Option<oneshot::Receiver<Result<OAuthLoopbackCallback, HomieErrorPayload>>>,
}

/// Managed registry of active ephemeral local `127.0.0.1` OAuth loopback callback listeners.
#[derive(Default)]
pub struct OAuthLoopbackRegistry {
    next_id: AtomicU64,
    flows: Arc<Mutex<HashMap<String, PendingLoopbackFlow>>>,
}

impl std::fmt::Debug for OAuthLoopbackRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let active = self.flows.lock().map_or(0, |map| map.len());
        f.debug_struct("OAuthLoopbackRegistry")
            .field("active_flows", &active)
            .finish_non_exhaustive()
    }
}

impl OAuthLoopbackRegistry {
    /// Binds a new ephemeral `127.0.0.1:0` loopback listener and returns its single-use
    /// `flow_id` and `redirect_uri` (`http://127.0.0.1:<port>/callback`).
    pub async fn start(&self) -> Result<OAuthLoopbackStart, HomieErrorPayload> {
        {
            let map = self
                .flows
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if map.len() >= MAX_CONCURRENT_FLOWS {
                return Err(HomieErrorPayload {
                    code: "limit_exceeded".to_owned(),
                    message: format!(
                        "too many pending OAuth loopback listeners (limit: {MAX_CONCURRENT_FLOWS})"
                    ),
                });
            }
        }
        let listener =
            TcpListener::bind(("127.0.0.1", 0))
                .await
                .map_err(|err| HomieErrorPayload {
                    code: "io".to_owned(),
                    message: format!("failed to bind local OAuth loopback listener: {err}"),
                })?;
        let port = listener
            .local_addr()
            .map_err(|err| HomieErrorPayload {
                code: "io".to_owned(),
                message: format!("failed to inspect OAuth loopback address: {err}"),
            })?
            .port();
        let redirect_uri = format!("http://127.0.0.1:{port}/callback");
        let seq = self.next_id.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        let flow_id = format!("oauth_{seq}");

        let (cancel_tx, cancel_rx) = oneshot::channel();
        let (result_tx, result_rx) = oneshot::channel();

        {
            let mut map = self
                .flows
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if map.len() >= MAX_CONCURRENT_FLOWS {
                return Err(HomieErrorPayload {
                    code: "limit_exceeded".to_owned(),
                    message: format!(
                        "too many pending OAuth loopback listeners (limit: {MAX_CONCURRENT_FLOWS})"
                    ),
                });
            }
            map.insert(
                flow_id.clone(),
                PendingLoopbackFlow {
                    cancel_tx: Some(cancel_tx),
                    result_rx: Some(result_rx),
                },
            );
        }

        let flows_cleanup = Arc::clone(&self.flows);
        let cleanup_id = flow_id.clone();
        tokio::spawn(async move {
            let outcome = run_loopback_listener(listener, port, cancel_rx).await;
            let unwaited_or_timed_out =
                outcome.as_ref().is_err_and(|err| err.code == "timeout") || result_tx.is_closed();
            let send_failed = result_tx.send(outcome).is_err();
            if send_failed || unwaited_or_timed_out {
                let mut map = flows_cleanup
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if map
                    .get(&cleanup_id)
                    .is_some_and(|entry| entry.result_rx.is_some() || send_failed)
                {
                    map.remove(&cleanup_id);
                }
            }
        });

        Ok(OAuthLoopbackStart {
            flow_id,
            redirect_uri,
        })
    }

    /// Awaits the single captured callback URL for `flow_id`, removing the flow once resolved.
    pub async fn wait(&self, flow_id: &str) -> Result<OAuthLoopbackCallback, HomieErrorPayload> {
        let rx = {
            let mut map = self
                .flows
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.get_mut(flow_id)
                .and_then(|entry| entry.result_rx.take())
        };
        let Some(rx) = rx else {
            return Err(HomieErrorPayload {
                code: "not_found".to_owned(),
                message: format!("no pending OAuth loopback flow '{flow_id}'"),
            });
        };

        let result = rx.await.unwrap_or_else(|_| {
            Err(HomieErrorPayload {
                code: "cancelled".to_owned(),
                message: "OAuth loopback listener cancelled".to_owned(),
            })
        });

        self.flows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(flow_id);

        result
    }

    /// Immediately cancels an active loopback listener and releases its local TCP port.
    pub fn cancel(&self, flow_id: &str) {
        let removed = self
            .flows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(flow_id);
        if let Some(mut entry) = removed
            && let Some(tx) = entry.cancel_tx.take()
        {
            let _ = tx.send(());
        }
    }

    /// Cancels every active loopback listener (invoked on desktop application exit).
    pub fn cancel_all(&self) {
        let drained: Vec<PendingLoopbackFlow> = {
            let mut map = self
                .flows
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.drain().map(|(_, entry)| entry).collect()
        };
        for mut entry in drained {
            if let Some(tx) = entry.cancel_tx.take() {
                let _ = tx.send(());
            }
        }
    }
}

async fn run_loopback_listener(
    listener: TcpListener,
    port: u16,
    mut cancel_rx: oneshot::Receiver<()>,
) -> Result<OAuthLoopbackCallback, HomieErrorPayload> {
    let deadline = tokio::time::sleep(LOOPBACK_TIMEOUT);
    tokio::pin!(deadline);

    loop {
        let stream = tokio::select! {
            _ = &mut cancel_rx => {
                return Err(HomieErrorPayload {
                    code: "cancelled".to_owned(),
                    message: "OAuth authorization cancelled".to_owned(),
                });
            }
            () = &mut deadline => {
                return Err(HomieErrorPayload {
                    code: "timeout".to_owned(),
                    message: "OAuth browser callback timed out after 5 minutes".to_owned(),
                });
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _)) => stream,
                    Err(err) => {
                        return Err(HomieErrorPayload {
                            code: "io".to_owned(),
                            message: format!("OAuth loopback accept failed: {err}"),
                        });
                    }
                }
            }
        };

        if let Some(callback_url) = handle_http_request(stream, port).await {
            return Ok(OAuthLoopbackCallback { callback_url });
        }
    }
}

async fn handle_http_request(mut stream: TcpStream, port: u16) -> Option<String> {
    let mut buf = vec![0_u8; MAX_HTTP_HEAD_BYTES];
    let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf))
        .await
        .ok()?
        .ok()?;
    if n == 0 {
        return None;
    }

    let head = String::from_utf8_lossy(&buf[..n]);
    if !is_allowed_loopback_host(&head, port) {
        let _ = write_http_response(&mut stream, "403 Forbidden", "text/plain", "Forbidden").await;
        return None;
    }

    let request_line = head.lines().next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?;
    let target = parts.next()?;

    if method != "GET" {
        let _ = write_http_response(
            &mut stream,
            "405 Method Not Allowed",
            "text/plain",
            "Method Not Allowed",
        )
        .await;
        return None;
    }

    if !(target == "/callback" || target.starts_with("/callback?")) {
        let _ = write_http_response(&mut stream, "204 No Content", "text/plain", "").await;
        return None;
    }

    let is_error_callback = target.split_once('?').is_some_and(|(_, query)| {
        query
            .split('&')
            .any(|pair| pair == "error" || pair.starts_with("error="))
    });
    let html = if is_error_callback {
        ERROR_HTML
    } else {
        SUCCESS_HTML
    };
    let _ = write_http_response(&mut stream, "200 OK", "text/html; charset=utf-8", html).await;
    Some(format!("http://127.0.0.1:{port}{target}"))
}

fn is_allowed_loopback_host(head: &str, port: u16) -> bool {
    let mut host_value: Option<&str> = None;
    for line in head.lines().skip(1) {
        let trimmed = line.trim_end_matches('\r');
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, value)) = trimmed.split_once(':')
            && name.trim().eq_ignore_ascii_case("host")
        {
            if host_value.is_some() {
                return false;
            }
            host_value = Some(value.trim());
        }
    }
    let Some(host) = host_value else {
        return false;
    };
    let expected_ip = format!("127.0.0.1:{port}");
    let expected_local = format!("localhost:{port}");
    host.eq_ignore_ascii_case(&expected_ip) || host.eq_ignore_ascii_case(&expected_local)
}

async fn write_http_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &str,
) -> std::io::Result<()> {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await?;
    stream.flush().await
}
