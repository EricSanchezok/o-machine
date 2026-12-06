// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unified Extension Plane WebSocket handler (`WS /v1/extension`) serving both server-supervised
//! local extensions and remote device nodes across all four Upcalls (`Capability`, `Hook`,
//! `Observe`, `Control`).

use axum::extract::ws::{CloseFrame, Message, WebSocket};
use axum::extract::{State, WebSocketUpgrade};
use axum::http::HeaderMap;
use axum::response::Response;
use futures_util::{SinkExt, StreamExt};
use kernel::gateway::{ExtensionFrameAction, ExtensionSession};
use kernel::observe::{ObserveRecv, ObserveSubscription};
use proto::wire::{ExtensionClientFrame, ExtensionServerFrame};
use tokio::sync::mpsc;

use super::auth::{error_response, extract_ws_upgrade_auth, map_kernel_error};
use super::ws::{OutboundWs, WsLoopConfig, run_full_duplex_ws, ws_message_to_payload};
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
    if !policy.planes.extension {
        return error_response(&GatewayError::Forbidden(format!(
            "token for '{}' lacks extension-plane permission",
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
        serve_extension_socket(state, socket, token, source_id, codec).await;
    })
}

async fn serve_extension_socket(
    state: ServerState,
    mut socket: WebSocket,
    token: String,
    source_id: proto::SourceId,
    codec: CodecKind,
) {
    let max_frame = state.config.max_ws_frame_bytes;
    let Some((session, server_rx, initial_observe)) =
        await_initial_register(&state, &mut socket, &token, codec, max_frame).await
    else {
        return;
    };
    tracing::info!(
        plane = "extension",
        source_id = %source_id,
        epoch = session.epoch(),
        codec = codec.subprotocol(),
        "gateway session connected"
    );

    let (out_tx, out_rx) = mpsc::channel::<OutboundWs>(256);
    let (observe_ctrl_tx, observe_ctrl_rx) =
        mpsc::unbounded_channel::<Option<ObserveSubscription>>();
    let forward_task = tokio::spawn(run_outbound_forwarder(
        server_rx,
        OutboundForwardCtx {
            observe_sub: initial_observe,
            observe_ctrl_rx,
            forward_tx: out_tx.clone(),
            session_revoked: session.revoked_token().clone(),
            shutdown: state.shutdown.clone(),
            codec,
            max_frame,
        },
    ));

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
            let observe_ctrl_tx = &observe_ctrl_tx;
            async move {
                let frame: ExtensionClientFrame = match codec.decode_frame(&payload, max_frame) {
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
                match kernel
                    .gateway()
                    .handle_extension_frame(session, frame)
                    .await
                {
                    Ok(ExtensionFrameAction::Handled(_)) => true,
                    Ok(ExtensionFrameAction::SetObserve(sub)) => {
                        let _ = observe_ctrl_tx.send(sub);
                        true
                    }
                    Err(err) => {
                        let _ = out_tx.send(OutboundWs::Close(1008, err.to_string())).await;
                        false
                    }
                }
            }
        },
    )
    .await;

    forward_task.abort();
    session.disconnect();
    tracing::info!(
        plane = "extension",
        source_id = %source_id,
        "gateway session disconnected"
    );
}

struct OutboundForwardCtx {
    observe_sub: Option<ObserveSubscription>,
    observe_ctrl_rx: mpsc::UnboundedReceiver<Option<ObserveSubscription>>,
    forward_tx: mpsc::Sender<OutboundWs>,
    session_revoked: kernel::CancelToken,
    shutdown: kernel::CancelToken,
    codec: CodecKind,
    max_frame: usize,
}

async fn run_outbound_forwarder(
    mut server_rx: mpsc::Receiver<ExtensionServerFrame>,
    mut ctx: OutboundForwardCtx,
) {
    loop {
        tokio::select! {
            biased;
            () = ctx.session_revoked.cancelled() => {
                let _ = ctx
                    .forward_tx
                    .send(OutboundWs::Close(1008, "session revoked or superseded".to_owned()))
                    .await;
                break;
            }
            () = ctx.shutdown.cancelled() => break,
            Some(next_sub) = ctx.observe_ctrl_rx.recv() => {
                ctx.observe_sub = next_sub;
            }
            maybe_cmd = server_rx.recv() => {
                let Some(cmd) = maybe_cmd else {
                    break;
                };
                if !encode_and_forward(&cmd, &ctx.forward_tx, ctx.codec, ctx.max_frame).await {
                    break;
                }
            }
            obs = recv_optional_observe(&mut ctx.observe_sub) => {
                let frame = match obs {
                    ObserveRecv::Event(event) => ExtensionServerFrame::ObserveEvent { event },
                    ObserveRecv::Lagged { channel, skipped } => {
                        ExtensionServerFrame::ObserveLagged { channel, skipped }
                    }
                    ObserveRecv::Closed => {
                        ctx.observe_sub = None;
                        continue;
                    }
                };
                if !encode_and_forward(&frame, &ctx.forward_tx, ctx.codec, ctx.max_frame).await {
                    break;
                }
            }
        }
    }
}

async fn recv_optional_observe(slot: &mut Option<ObserveSubscription>) -> ObserveRecv {
    match slot.as_mut() {
        Some(sub) => sub.recv().await,
        None => std::future::pending().await,
    }
}

async fn encode_and_forward(
    frame: &ExtensionServerFrame,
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

async fn await_initial_register(
    state: &ServerState,
    socket: &mut WebSocket,
    token: &str,
    codec: CodecKind,
    max_frame: usize,
) -> Option<(
    ExtensionSession,
    mpsc::Receiver<ExtensionServerFrame>,
    Option<ObserveSubscription>,
)> {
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

        let frame: ExtensionClientFrame = match codec.decode_frame(&payload, max_frame) {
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

        if let ExtensionClientFrame::Register(reg) = frame {
            match state.kernel.gateway().connect_extension(token, reg).await {
                Ok(triple) => return Some(triple),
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
            "first extension frame must be 'register'",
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
