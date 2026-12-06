// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Non-exclusive Control Plane read-only observation WebSocket handler (`WS /v1/observe`).
//!
//! Multiple concurrent UI windows or CLI watchers authenticating under the same `SourceId`
//! may subscribe simultaneously without displacing one another or any `WS /v1/extension` node.

use axum::extract::ws::{CloseFrame, Message, WebSocket};
use axum::extract::{State, WebSocketUpgrade};
use axum::http::HeaderMap;
use axum::response::Response;
use futures_util::{SinkExt, StreamExt};
use kernel::observe::{ObserveRecv, ObserveSubscription};
use proto::observe::ObserveFilter;
use proto::wire::{ObserveClientFrame, ObserveServerFrame};
use tokio::sync::mpsc;

use super::auth::{error_response, extract_ws_upgrade_auth, map_kernel_error};
use super::ws::{
    OutboundWs, WsLoopConfig, payload_to_ws_message, run_full_duplex_ws, ws_message_to_payload,
};
use super::{MaybePeerIp, ServerState};
use crate::codec::CodecKind;
use crate::error::GatewayError;

pub(super) async fn handle_ws_upgrade(
    State(state): State<ServerState>,
    MaybePeerIp(peer_ip): MaybePeerIp,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let client_ip = state.resolve_client_ip(peer_ip, &headers);
    if let Err(err) = state.check_auth_allowed(client_ip) {
        return error_response(&err);
    }
    let auth = match extract_ws_upgrade_auth(&headers) {
        Ok(auth) => auth,
        Err(err) => {
            if matches!(err, GatewayError::Unauthorized(_)) {
                state.record_auth_failure(client_ip);
            }
            return error_response(&err);
        }
    };

    let policy = match state.kernel.gateway().authenticate(&auth.token) {
        Ok(policy) => policy,
        Err(err) => {
            state.record_auth_failure(client_ip);
            return error_response(&map_kernel_error(&err));
        }
    };
    if !policy.planes.control {
        return error_response(&GatewayError::Forbidden(format!(
            "token for '{}' lacks control-plane permission",
            policy.source_id
        )));
    }
    if policy.extension.is_some() {
        return error_response(&GatewayError::Forbidden(format!(
            "extension token for '{}' must use WS /v1/extension rather than WS /v1/observe",
            policy.source_id
        )));
    }

    let ws_permit = match state.try_acquire_ws_permit() {
        Ok(permit) => permit,
        Err(err) => return error_response(&err),
    };

    let max_frame = state.config.max_ws_frame_bytes;
    let mut upgrade = ws.max_frame_size(max_frame).max_message_size(max_frame);
    if let Some(proto) = auth.echo_subprotocol {
        upgrade = upgrade.protocols([proto]);
    }

    let codec = auth.codec;
    let token = auth.token;
    let source_id = policy.source_id;
    upgrade.on_upgrade(move |socket| async move {
        let _ws_permit = ws_permit;
        serve_observe_socket(state, socket, token, source_id, codec).await;
    })
}

async fn serve_observe_socket(
    state: ServerState,
    mut socket: WebSocket,
    token: String,
    source_id: proto::SourceId,
    codec: CodecKind,
) {
    let max_frame = state.config.max_ws_frame_bytes;
    let Some((initial_sub, token_revoked)) =
        await_initial_subscribe(&state, &mut socket, &token, codec, max_frame).await
    else {
        return;
    };
    tracing::info!(
        plane = "observe",
        source_id = %source_id,
        codec = codec.subprotocol(),
        "gateway observe session connected"
    );

    let (out_tx, out_rx) = mpsc::channel::<OutboundWs>(256);
    let (resub_tx, resub_rx) = mpsc::unbounded_channel::<(ObserveSubscription, ObserveFilter)>();
    let forward_task = tokio::spawn(run_observe_forwarder(ObserveForwardCtx {
        observe_sub: initial_sub,
        resub_rx,
        forward_tx: out_tx.clone(),
        token_revoked: token_revoked.clone(),
        shutdown: state.shutdown.clone(),
        codec,
        max_frame,
    }));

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
            let out_tx = &out_tx;
            let resub_tx = &resub_tx;
            let token_revoked = &token_revoked;
            async move {
                if token_revoked.is_cancelled() {
                    return false;
                }
                let frame: ObserveClientFrame = match codec.decode_frame(&payload, max_frame) {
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
                match frame {
                    ObserveClientFrame::Subscribe { filter } => {
                        let next_sub = kernel.gateway().resubscribe_observe(filter.clone());
                        resub_tx.send((next_sub, filter)).is_ok()
                    }
                }
            }
        },
    )
    .await;

    forward_task.abort();
    tracing::info!(
        plane = "observe",
        source_id = %source_id,
        "gateway observe session disconnected"
    );
}

struct ObserveForwardCtx {
    observe_sub: ObserveSubscription,
    resub_rx: mpsc::UnboundedReceiver<(ObserveSubscription, ObserveFilter)>,
    forward_tx: mpsc::Sender<OutboundWs>,
    token_revoked: kernel::CancelToken,
    shutdown: kernel::CancelToken,
    codec: CodecKind,
    max_frame: usize,
}

async fn run_observe_forwarder(mut ctx: ObserveForwardCtx) {
    loop {
        tokio::select! {
            biased;
            () = ctx.token_revoked.cancelled() => {
                let _ = ctx
                    .forward_tx
                    .send(OutboundWs::Close(1008, "token revoked".to_owned()))
                    .await;
                break;
            }
            () = ctx.shutdown.cancelled() => break,
            Some((next_sub, filter)) = ctx.resub_rx.recv() => {
                ctx.observe_sub = next_sub;
                let ack = ObserveServerFrame::Subscribed { filter };
                if !encode_and_forward(&ack, &ctx.forward_tx, ctx.codec, ctx.max_frame).await {
                    break;
                }
            }
            obs = ctx.observe_sub.recv() => {
                let frame = match obs {
                    ObserveRecv::Event(event) => ObserveServerFrame::Event { event },
                    ObserveRecv::Lagged { channel, skipped } => {
                        ObserveServerFrame::Lagged { channel, skipped }
                    }
                    ObserveRecv::Closed => break,
                };
                if !encode_and_forward(&frame, &ctx.forward_tx, ctx.codec, ctx.max_frame).await {
                    break;
                }
            }
        }
    }
}

async fn encode_and_forward(
    frame: &ObserveServerFrame,
    forward_tx: &mpsc::Sender<OutboundWs>,
    codec: CodecKind,
    max_frame: usize,
) -> bool {
    match codec.encode_frame(frame, max_frame) {
        Ok(payload) => forward_tx.send(OutboundWs::Payload(payload)).await.is_ok(),
        Err(err) => {
            let _ = forward_tx
                .send(OutboundWs::Close(1009, err.to_string()))
                .await;
            false
        }
    }
}

async fn await_initial_subscribe(
    state: &ServerState,
    socket: &mut WebSocket,
    token: &str,
    codec: CodecKind,
    max_frame: usize,
) -> Option<(ObserveSubscription, kernel::CancelToken)> {
    let deadline = tokio::time::Instant::now() + state.config.register_timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            close_with_reason(state, socket, 1008, "observe subscribe timeout").await;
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
                close_with_reason(state, socket, 1008, "observe subscribe timeout").await;
                return None;
            }
        };

        if matches!(next, Message::Close(_)) {
            return None;
        }
        let Some(payload) = ws_message_to_payload(next) else {
            continue;
        };

        let frame: ObserveClientFrame = match codec.decode_frame(&payload, max_frame) {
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

        match frame {
            ObserveClientFrame::Subscribe { filter } => {
                let (sub, token_revoked, _source_id) = match state
                    .kernel
                    .gateway()
                    .open_observe_stream(token, filter.clone())
                {
                    Ok(opened) => opened,
                    Err(err) => {
                        close_with_reason(state, socket, 1008, &err.to_string()).await;
                        return None;
                    }
                };
                let ack = ObserveServerFrame::Subscribed { filter };
                let ack_payload = match codec.encode_frame(&ack, max_frame) {
                    Ok(payload) => payload,
                    Err(err) => {
                        close_with_reason(state, socket, 1009, &err.to_string()).await;
                        return None;
                    }
                };
                let ack_msg = payload_to_ws_message(ack_payload);
                match state
                    .shutdown
                    .run_until_cancelled(tokio::time::timeout(
                        state.config.write_timeout,
                        socket.send(ack_msg),
                    ))
                    .await
                {
                    Some(Ok(Ok(()))) => return Some((sub, token_revoked)),
                    _ => return None,
                }
            }
        }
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
