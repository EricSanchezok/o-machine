// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Capability Plane remote-node reverse WebSocket handler (`WS /v1/capability`).

use axum::extract::ws::{CloseFrame, Message, WebSocket};
use axum::extract::{State, WebSocketUpgrade};
use axum::http::HeaderMap;
use axum::response::Response;
use futures_util::{SinkExt, StreamExt};
use kernel::capability::CapabilitySession;
use proto::wire::{CapabilityNodeFrame, CapabilityServerFrame};
use tokio::sync::mpsc;

use super::ServerState;
use super::auth::{error_response, extract_ws_upgrade_auth, map_kernel_error};
use super::ws::{OutboundWs, WsLoopConfig, run_full_duplex_ws, ws_message_to_payload};
use crate::codec::CodecKind;
use crate::error::GatewayError;

pub(super) async fn handle_ws_upgrade(
    State(state): State<ServerState>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let auth = match extract_ws_upgrade_auth(&headers) {
        Ok(auth) => auth,
        Err(err) => return error_response(&err),
    };

    let policy = match state.kernel.gateway().authenticate(&auth.token) {
        Ok(policy) => policy,
        Err(err) => return error_response(&map_kernel_error(&err)),
    };
    if !policy.planes.capability {
        return error_response(&GatewayError::Forbidden(format!(
            "token for '{}' lacks capability-plane permission",
            policy.source_id
        )));
    }

    let max_frame = state.config.max_ws_frame_bytes;
    let mut upgrade = ws.max_frame_size(max_frame).max_message_size(max_frame);
    if let Some(proto) = auth.echo_subprotocol {
        upgrade = upgrade.protocols([proto]);
    }

    let codec = auth.codec;
    let token = auth.token;
    let source_id = policy.source_id;
    upgrade.on_upgrade(move |socket| async move {
        serve_capability_socket(state, socket, token, source_id, codec).await;
    })
}

async fn serve_capability_socket(
    state: ServerState,
    mut socket: WebSocket,
    token: String,
    source_id: proto::SourceId,
    codec: CodecKind,
) {
    let max_frame = state.config.max_ws_frame_bytes;
    let Some((session, mut inbound_rx)) =
        await_initial_register(&state, &mut socket, &token, codec, max_frame).await
    else {
        return;
    };
    tracing::info!(
        plane = "capability",
        source_id = %source_id,
        codec = codec.subprotocol(),
        "gateway session connected"
    );

    let (out_tx, out_rx) = mpsc::channel::<OutboundWs>(256);
    let forward_tx = out_tx.clone();
    let forward_shutdown = state.shutdown.clone();
    let session_revoked = session.revoked_token().clone();
    let forward_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;
                () = session_revoked.cancelled() => {
                    let _ = forward_tx
                        .send(OutboundWs::Close(1008, "token revoked".to_owned()))
                        .await;
                    break;
                }
                () = forward_shutdown.cancelled() => break,
                maybe_cmd = inbound_rx.recv() => {
                    let Some(cmd) = maybe_cmd else {
                        break;
                    };
                    match codec.encode_frame(&cmd, max_frame) {
                        Ok(payload) => {
                            if forward_tx.send(OutboundWs::Payload(payload)).await.is_err() {
                                break;
                            }
                        }
                        Err(err) => {
                            let _ = forward_tx
                                .send(OutboundWs::Close(1009, err.to_string()))
                                .await;
                            break;
                        }
                    }
                }
            }
        }
    });

    let loop_cfg = WsLoopConfig {
        ping_interval: state.config.ping_interval,
        pong_timeout: state.config.pong_timeout,
        write_timeout: state.config.write_timeout,
    };

    run_full_duplex_ws(
        socket,
        out_rx,
        loop_cfg,
        state.shutdown.clone(),
        |payload| {
            let kernel = &state.kernel;
            let session = &session;
            let out_tx = &out_tx;
            async move {
                let frame: CapabilityNodeFrame = match codec.decode_frame(&payload, max_frame) {
                    Ok(frame) => frame,
                    Err(err) => {
                        let code = match err {
                            GatewayError::FrameTooLarge { .. } => 1009,
                            _ => 1007,
                        };
                        let _ = out_tx.send(OutboundWs::Close(code, err.to_string())).await;
                        return false;
                    }
                };
                if let Err(err) = kernel.gateway().handle_capability_frame(session, frame) {
                    let _ = out_tx.send(OutboundWs::Close(1008, err.to_string())).await;
                    return false;
                }
                true
            }
        },
    )
    .await;

    forward_task.abort();
    session.disconnect();
    tracing::info!(
        plane = "capability",
        source_id = %source_id,
        "gateway session disconnected"
    );
}

async fn await_initial_register(
    state: &ServerState,
    socket: &mut WebSocket,
    token: &str,
    codec: CodecKind,
    max_frame: usize,
) -> Option<(CapabilitySession, mpsc::Receiver<CapabilityServerFrame>)> {
    let deadline = tokio::time::Instant::now() + state.config.register_timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            close_with_reason(state, socket, 1008, "registration timeout").await;
            return None;
        }
        let next = match tokio::time::timeout(
            remaining,
            state.shutdown.run_until_cancelled(socket.next()),
        )
        .await
        {
            Ok(Some(Some(Ok(msg)))) => msg,
            Ok(Some(Some(Err(_)) | None) | None) => return None,
            Err(_) => {
                close_with_reason(state, socket, 1008, "registration timeout").await;
                return None;
            }
        };

        if matches!(next, Message::Close(_)) {
            return None;
        }
        let Some(payload) = ws_message_to_payload(next) else {
            continue;
        };

        let frame: CapabilityNodeFrame = match codec.decode_frame(&payload, max_frame) {
            Ok(frame) => frame,
            Err(err) => {
                let code = match err {
                    GatewayError::FrameTooLarge { .. } => 1009,
                    _ => 1007,
                };
                close_with_reason(state, socket, code, &err.to_string()).await;
                return None;
            }
        };

        if let CapabilityNodeFrame::Register { source, groups } = frame {
            match state
                .kernel
                .gateway()
                .connect_capability(token, &source, groups)
            {
                Ok(pair) => return Some(pair),
                Err(err) => {
                    close_with_reason(state, socket, 1008, &err.to_string()).await;
                    return None;
                }
            }
        }
        close_with_reason(
            state,
            socket,
            1008,
            "first capability frame must be 'register'",
        )
        .await;
        return None;
    }
}

async fn close_with_reason(state: &ServerState, socket: &mut WebSocket, code: u16, reason: &str) {
    let close_fut = async {
        let _ = socket
            .send(Message::Close(Some(CloseFrame {
                code,
                reason: reason.to_owned().into(),
            })))
            .await;
        let _ = socket.close().await;
    };
    let _ = state
        .shutdown
        .run_until_cancelled(tokio::time::timeout(state.config.write_timeout, close_fut))
        .await;
}
