// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unified Extension Plane WebSocket handler (`WS /v1/extension`) serving both server-supervised
//! local extensions and remote device nodes across all Upcalls (`Capability`, `Skill`, `Hook`,
//! `Signal`, `Control`).

use axum::extract::ws::{Message, WebSocket};
use axum::extract::{State, WebSocketUpgrade};
use axum::http::HeaderMap;
use axum::response::Response;
use futures_util::StreamExt;
use kernel::gateway::{ExtensionFrameAction, ExtensionSession};
use kernel::signal::{SignalRecv, SignalSubscription};
use proto::wire::{ExtensionClientFrame, ExtensionServerFrame};
use tokio::sync::mpsc;

use super::auth::{error_response, extract_ws_upgrade_auth, map_kernel_error};
use super::ws::{
    OutboundWs, WsLoopConfig, close_ws_with_reason, encode_and_send_frame,
    encode_and_send_signal_frame, run_full_duplex_ws, send_initial_frame, ws_message_to_payload,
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
    let Some((session, server_rx, initial_signal)) =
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

    let (high_tx, high_rx) = mpsc::channel::<OutboundWs>(256);
    let (low_tx, low_rx) = mpsc::channel::<OutboundWs>(128);
    let (signal_ctrl_tx, signal_ctrl_rx) = mpsc::channel::<Option<SignalSubscription>>(16);

    let upcall_task = tokio::spawn(forward_upcall_frames(
        server_rx,
        high_tx.clone(),
        session.revoked_token().clone(),
        state.shutdown.clone(),
        codec,
        max_frame,
    ));
    let signal_task = tokio::spawn(forward_signal_frames(SignalForwardCtx {
        signal_sub: initial_signal,
        signal_ctrl_rx,
        low_tx,
        session_revoked: session.revoked_token().clone(),
        shutdown: state.shutdown.clone(),
        codec,
        max_frame,
    }));

    let loop_cfg = WsLoopConfig {
        ping_interval: state.config.ping_interval,
        pong_timeout: state.config.pong_timeout,
        write_timeout: state.config.write_timeout,
    };

    let disconnect_reason = run_full_duplex_ws(
        socket,
        high_rx,
        Some(low_rx),
        loop_cfg,
        state.shutdown.clone(),
        |payload| {
            let kernel = &state.kernel;
            let session = &session;
            let high_tx = &high_tx;
            let signal_ctrl_tx = &signal_ctrl_tx;
            async move {
                let frame: ExtensionClientFrame = match codec.decode_frame(&payload, max_frame) {
                    Ok(frame) => frame,
                    Err(err) => {
                        let code = match err {
                            GatewayError::FrameTooLarge { .. } => 1009,
                            _ => 1007,
                        };
                        let _ = high_tx.send(OutboundWs::Close(code, err.to_string())).await;
                        return false;
                    }
                };
                match kernel
                    .gateway()
                    .handle_extension_frame(session, frame)
                    .await
                {
                    Ok(ExtensionFrameAction::Handled(_)) => true,
                    Ok(ExtensionFrameAction::SetSignal(sub)) => {
                        signal_ctrl_tx.send(sub.map(|boxed| *boxed)).await.is_ok()
                    }
                    Err(err) => {
                        let _ = high_tx.send(OutboundWs::Close(1008, err.to_string())).await;
                        false
                    }
                }
            }
        },
    )
    .await;

    upcall_task.abort();
    signal_task.abort();
    session.disconnect();
    tracing::info!(
        plane = "extension",
        source_id = %source_id,
        reason = %disconnect_reason,
        "gateway session disconnected"
    );
}

struct SignalForwardCtx {
    signal_sub: Option<SignalSubscription>,
    signal_ctrl_rx: mpsc::Receiver<Option<SignalSubscription>>,
    low_tx: mpsc::Sender<OutboundWs>,
    session_revoked: kernel::CancelToken,
    shutdown: kernel::CancelToken,
    codec: CodecKind,
    max_frame: usize,
}

async fn forward_upcall_frames(
    mut server_rx: mpsc::Receiver<ExtensionServerFrame>,
    high_tx: mpsc::Sender<OutboundWs>,
    session_revoked: kernel::CancelToken,
    shutdown: kernel::CancelToken,
    codec: CodecKind,
    max_frame: usize,
) {
    loop {
        tokio::select! {
            biased;
            () = session_revoked.cancelled() => {
                let _ = high_tx
                    .send(OutboundWs::Close(1008, "session revoked or superseded".to_owned()))
                    .await;
                break;
            }
            () = shutdown.cancelled() => break,
            maybe_cmd = server_rx.recv() => {
                let Some(cmd) = maybe_cmd else {
                    break;
                };
                if !encode_and_send_frame(&cmd, &high_tx, codec, max_frame).await {
                    break;
                }
            }
        }
    }
}

async fn forward_signal_frames(mut ctx: SignalForwardCtx) {
    loop {
        tokio::select! {
            biased;
            () = ctx.session_revoked.cancelled() => break,
            () = ctx.shutdown.cancelled() => break,
            maybe_next = ctx.signal_ctrl_rx.recv() => {
                let Some(next_sub) = maybe_next else {
                    break;
                };
                ctx.signal_sub = next_sub;
            }
            sig = recv_optional_signal(&mut ctx.signal_sub) => {
                let ok = match sig {
                    SignalRecv::Signal(signal) => {
                        encode_and_send_signal_frame(
                            &signal,
                            || ExtensionServerFrame::SignalLagged {
                                channel: signal.channel(),
                                skipped: 1,
                            },
                            &ctx.low_tx,
                            ctx.codec,
                            ctx.max_frame,
                        )
                        .await
                    }
                    SignalRecv::Lagged { channel, skipped } => {
                        let frame = ExtensionServerFrame::SignalLagged { channel, skipped };
                        encode_and_send_frame(&frame, &ctx.low_tx, ctx.codec, ctx.max_frame).await
                    }
                    SignalRecv::Closed => {
                        ctx.signal_sub = None;
                        continue;
                    }
                };
                if !ok {
                    break;
                }
            }
        }
    }
}

async fn recv_optional_signal(slot: &mut Option<SignalSubscription>) -> SignalRecv {
    match slot.as_mut() {
        Some(sub) => sub.recv().await,
        None => std::future::pending().await,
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
    Option<SignalSubscription>,
)> {
    let deadline = tokio::time::Instant::now() + state.config.register_timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            close_ws_with_reason(
                &state.shutdown,
                state.config.write_timeout,
                socket,
                1008,
                "registration timeout",
            )
            .await;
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
                close_ws_with_reason(
                    &state.shutdown,
                    state.config.write_timeout,
                    socket,
                    1008,
                    "registration timeout",
                )
                .await;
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
                close_ws_with_reason(
                    &state.shutdown,
                    state.config.write_timeout,
                    socket,
                    code,
                    &err.to_string(),
                )
                .await;
                return None;
            }
        };

        if let ExtensionClientFrame::Register(reg) = frame {
            return complete_initial_register(state, socket, token, *reg, codec, max_frame).await;
        }
        close_ws_with_reason(
            &state.shutdown,
            state.config.write_timeout,
            socket,
            1008,
            "first extension frame must be 'register'",
        )
        .await;
        return None;
    }
}

async fn complete_initial_register(
    state: &ServerState,
    socket: &mut WebSocket,
    token: &str,
    reg: proto::wire::ExtensionRegistration,
    codec: CodecKind,
    max_frame: usize,
) -> Option<(
    ExtensionSession,
    mpsc::Receiver<ExtensionServerFrame>,
    Option<SignalSubscription>,
)> {
    match state.kernel.gateway().connect_extension(token, reg).await {
        Ok((session, mut server_rx, initial_signal)) => {
            // Flush the guaranteed initial `Registered` handshake ack onto the WebSocket
            // before returning so no concurrent signal or upcall lane can overtake it.
            if let Ok(initial_frame) = server_rx.try_recv()
                && !send_initial_frame(
                    &state.shutdown,
                    state.config.write_timeout,
                    socket,
                    &initial_frame,
                    codec,
                    max_frame,
                )
                .await
            {
                session.disconnect();
                return None;
            }
            Some((session, server_rx, initial_signal))
        }
        Err(err) => {
            close_ws_with_reason(
                &state.shutdown,
                state.config.write_timeout,
                socket,
                1008,
                &err.to_string(),
            )
            .await;
            None
        }
    }
}
