// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Non-exclusive Control Plane Signal Bus WebSocket handler (`WS /v1/signal`).
//!
//! Multiple concurrent UI windows or CLI watchers authenticating under the same `SourceId`
//! may subscribe simultaneously without displacing one another or any `WS /v1/extension` node.

use axum::extract::ws::{Message, WebSocket};
use axum::extract::{State, WebSocketUpgrade};
use axum::http::HeaderMap;
use axum::response::Response;
use futures_util::StreamExt;
use kernel::KernelError;
use kernel::gateway::SignalSession;
use kernel::signal::{SignalRecv, SignalSubscription};
use proto::signal::SignalFilter;
use proto::wire::{SignalClientFrame, SignalServerFrame};
use tokio::sync::mpsc;

use super::auth::{error_response, extract_ws_upgrade_auth, map_kernel_error};
use super::ws::{
    OutboundWs, WsLoopConfig, close_ws_with_reason, encode_and_send_frame,
    encode_and_send_signal_frame, payload_to_ws_message, run_full_duplex_ws, ws_message_to_payload,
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
            "extension token for '{}' must use WS /v1/extension rather than WS /v1/signal",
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
    let formats = super::presentation_formats(&headers);
    let source_id = policy.source_id;
    upgrade.on_upgrade(move |socket| async move {
        let _ws_permit = ws_permit;
        serve_signal_socket(state, socket, token, source_id, formats, codec).await;
    })
}

async fn serve_signal_socket(
    state: ServerState,
    mut socket: WebSocket,
    token: String,
    source_id: proto::SourceId,
    formats: proto::PresentationFormats,
    codec: CodecKind,
) {
    let max_frame = state.config.max_ws_frame_bytes;
    let Some((session, initial_sub)) =
        await_initial_subscribe(&state, &mut socket, &token, formats, codec, max_frame).await
    else {
        return;
    };
    let token_revoked = session.revoked_token().clone();
    tracing::info!(
        plane = "signal",
        source_id = %source_id,
        codec = codec.subprotocol(),
        "gateway signal session connected"
    );

    let (out_tx, out_rx) = mpsc::channel::<OutboundWs>(256);
    let (resub_tx, resub_rx) = mpsc::channel::<(SignalSubscription, SignalFilter)>(16);
    let forward_task = tokio::spawn(run_signal_forwarder(SignalForwardCtx {
        signal_sub: initial_sub,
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

    let disconnect_reason = run_full_duplex_ws(
        socket,
        out_rx,
        None,
        loop_cfg,
        state.shutdown.clone(),
        |payload| {
            let session = &session;
            let out_tx = &out_tx;
            let resub_tx = &resub_tx;
            let token_revoked = &token_revoked;
            async move {
                if token_revoked.is_cancelled() {
                    return false;
                }
                let frame: SignalClientFrame = match codec.decode_frame(&payload, max_frame) {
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
                    SignalClientFrame::Subscribe { filter } => {
                        match session.resubscribe(filter.clone()) {
                            Ok(next_sub) => resub_tx.send((next_sub, filter)).await.is_ok(),
                            Err(err) => {
                                let err_frame = SignalServerFrame::Error {
                                    code: err.code().to_owned(),
                                    message: err.to_string(),
                                };
                                let _ = encode_and_send_frame(&err_frame, out_tx, codec, max_frame)
                                    .await;
                                let close_code = signal_error_close_code(&err);
                                let _ = out_tx
                                    .send(OutboundWs::Close(close_code, err.to_string()))
                                    .await;
                                false
                            }
                        }
                    }
                }
            }
        },
    )
    .await;

    forward_task.abort();
    session.disconnect();
    tracing::info!(
        plane = "signal",
        source_id = %source_id,
        reason = %disconnect_reason,
        "gateway signal session disconnected"
    );
}

const fn signal_error_close_code(err: &KernelError) -> u16 {
    match err {
        KernelError::InvalidArgument(_) | KernelError::InvalidId(_) => 1007,
        _ => 1008,
    }
}

struct SignalForwardCtx {
    signal_sub: SignalSubscription,
    resub_rx: mpsc::Receiver<(SignalSubscription, SignalFilter)>,
    forward_tx: mpsc::Sender<OutboundWs>,
    token_revoked: kernel::CancelToken,
    shutdown: kernel::CancelToken,
    codec: CodecKind,
    max_frame: usize,
}

async fn run_signal_forwarder(mut ctx: SignalForwardCtx) {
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
            maybe_resub = ctx.resub_rx.recv() => {
                let Some((next_sub, filter)) = maybe_resub else {
                    break;
                };
                ctx.signal_sub = next_sub;
                let ack = SignalServerFrame::Subscribed { filter };
                if !encode_and_send_frame(&ack, &ctx.forward_tx, ctx.codec, ctx.max_frame).await {
                    break;
                }
            }
            sig = ctx.signal_sub.recv() => {
                let ok = match sig {
                    SignalRecv::Signal(signal) => {
                        encode_and_send_signal_frame(
                            &signal,
                            || SignalServerFrame::Lagged {
                                channel: signal.channel(),
                                skipped: 1,
                            },
                            &ctx.forward_tx,
                            ctx.codec,
                            ctx.max_frame,
                        )
                        .await
                    }
                    SignalRecv::Lagged { channel, skipped } => {
                        let frame = SignalServerFrame::Lagged { channel, skipped };
                        encode_and_send_frame(&frame, &ctx.forward_tx, ctx.codec, ctx.max_frame)
                            .await
                    }
                    SignalRecv::Closed => {
                        let _ = ctx
                            .forward_tx
                            .send(OutboundWs::Close(1001, "signal bus closed".to_owned()))
                            .await;
                        break;
                    }
                };
                if !ok {
                    break;
                }
            }
        }
    }
}

async fn await_initial_subscribe(
    state: &ServerState,
    socket: &mut WebSocket,
    token: &str,
    formats: proto::PresentationFormats,
    codec: CodecKind,
    max_frame: usize,
) -> Option<(SignalSession, SignalSubscription)> {
    let deadline = tokio::time::Instant::now() + state.config.register_timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            close_ws_with_reason(
                &state.shutdown,
                state.config.write_timeout,
                socket,
                1008,
                "signal subscribe timeout",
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
                    "signal subscribe timeout",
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

        let frame: SignalClientFrame = match codec.decode_frame(&payload, max_frame) {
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

        match frame {
            SignalClientFrame::Subscribe { filter } => {
                return complete_initial_subscribe(
                    state, socket, token, filter, formats, codec, max_frame,
                )
                .await;
            }
        }
    }
}

async fn complete_initial_subscribe(
    state: &ServerState,
    socket: &mut WebSocket,
    token: &str,
    filter: SignalFilter,
    formats: proto::PresentationFormats,
    codec: CodecKind,
    max_frame: usize,
) -> Option<(SignalSession, SignalSubscription)> {
    let (session, sub) =
        match state
            .kernel
            .gateway()
            .open_signal_stream_with_formats(token, filter.clone(), formats)
        {
            Ok(opened) => opened,
            Err(err) => {
                let err_frame = SignalServerFrame::Error {
                    code: err.code().to_owned(),
                    message: err.to_string(),
                };
                if let Ok(encoded) = codec.encode_frame(&err_frame, max_frame) {
                    let _ = state
                        .shutdown
                        .run_until_cancelled(tokio::time::timeout(
                            state.config.write_timeout,
                            socket.send(payload_to_ws_message(encoded)),
                        ))
                        .await;
                }
                close_ws_with_reason(
                    &state.shutdown,
                    state.config.write_timeout,
                    socket,
                    signal_error_close_code(&err),
                    &err.to_string(),
                )
                .await;
                return None;
            }
        };
    let ack = SignalServerFrame::Subscribed { filter };
    let ack_payload = match codec.encode_frame(&ack, max_frame) {
        Ok(payload) => payload,
        Err(err) => {
            close_ws_with_reason(
                &state.shutdown,
                state.config.write_timeout,
                socket,
                1009,
                &err.to_string(),
            )
            .await;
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
        Some(Ok(Ok(()))) => Some((session, sub)),
        _ => None,
    }
}
