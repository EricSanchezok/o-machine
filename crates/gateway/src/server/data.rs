// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Data Plane full-duplex WebSocket handler (`WS /v1/data`).

use axum::extract::ws::WebSocket;
use axum::extract::{Query, State, WebSocketUpgrade};
use axum::http::HeaderMap;
use axum::response::Response;
use kernel::KernelError;
use kernel::gateway::DataSession;
use proto::event::{Source, StreamFrame};
use proto::wire::{DataClientFrame, DataServerFrame};
use serde::Deserialize;
use tokio::sync::mpsc;

use super::auth::{error_response, extract_ws_upgrade_auth, map_kernel_error};
use super::ws::{OutboundWs, WsLoopConfig, run_full_duplex_ws};
use super::{MaybePeerIp, ServerState};
use crate::codec::{CodecKind, WirePayload};
use crate::error::GatewayError;

#[derive(Debug, Default, Deserialize)]
pub(super) struct DataQuery {
    #[serde(default)]
    kind: Option<String>,
}

pub(super) async fn handle_ws_upgrade(
    State(state): State<ServerState>,
    MaybePeerIp(peer_ip): MaybePeerIp,
    headers: HeaderMap,
    Query(query): Query<DataQuery>,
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
    if !policy.planes.data {
        return error_response(&GatewayError::Forbidden(format!(
            "token for '{}' lacks data-plane permission",
            policy.source_id
        )));
    }

    let kind = query
        .kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("client")
        .to_owned();
    let source = Source::new(policy.source_id, kind);

    let ws_permit = match state.try_acquire_ws_permit() {
        Ok(permit) => permit,
        Err(err) => return error_response(&err),
    };

    let formats = super::presentation_formats(&headers);
    let (session, server_rx) =
        match state
            .kernel
            .gateway()
            .connect_data_with_formats(&auth.token, source, formats)
        {
            Ok(pair) => pair,
            Err(err) => return error_response(&map_kernel_error(&err)),
        };

    let max_frame = state.config.max_ws_frame_bytes;
    let mut upgrade = ws.max_frame_size(max_frame).max_message_size(max_frame);
    if let Some(proto) = auth.echo_subprotocol {
        upgrade = upgrade.protocols([proto]);
    }

    let codec = auth.codec;
    upgrade.on_upgrade(move |socket| async move {
        let _ws_permit = ws_permit;
        run_data_socket(state, session, server_rx, codec, socket).await;
    })
}

async fn run_data_socket(
    state: ServerState,
    session: DataSession,
    mut server_rx: mpsc::Receiver<DataServerFrame>,
    codec: CodecKind,
    socket: WebSocket,
) {
    let session_id = session.session_id();
    let source_id = session.source_id().clone();
    tracing::info!(
        plane = "data",
        session_id,
        source_id = %source_id,
        codec = codec.subprotocol(),
        "gateway session connected"
    );

    let max_frame = state.config.max_ws_frame_bytes;
    let (out_tx, out_rx) = mpsc::channel::<OutboundWs>(256);

    // Forward kernel-originated `DataServerFrame`s into the encoded WebSocket writer queue,
    // and immediately close the session with `Close(1008)` if its bearer token is revoked.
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
                maybe_frame = server_rx.recv() => {
                    let Some(frame) = maybe_frame else {
                        break;
                    };
                    match codec.encode_frame(&frame, max_frame) {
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

    let disconnect_reason = run_full_duplex_ws(
        socket,
        out_rx,
        None,
        loop_cfg,
        state.shutdown.clone(),
        |payload| handle_inbound_payload(&state, &session, &out_tx, codec, max_frame, payload),
    )
    .await;

    forward_task.abort();
    session.disconnect();
    tracing::info!(
        plane = "data",
        session_id,
        source_id = %source_id,
        reason = %disconnect_reason,
        "gateway session disconnected"
    );
}

async fn handle_inbound_payload(
    state: &ServerState,
    session: &DataSession,
    out_tx: &mpsc::Sender<OutboundWs>,
    codec: CodecKind,
    max_frame: usize,
    payload: WirePayload,
) -> bool {
    let frame: DataClientFrame = match codec.decode_frame(&payload, max_frame) {
        Ok(frame) => frame,
        Err(err) => {
            let close_code = match err {
                GatewayError::FrameTooLarge { .. } => 1009,
                _ => 1007,
            };
            send_stream_error(out_tx, codec, max_frame, err.code(), err.to_string(), false).await;
            let _ = out_tx
                .send(OutboundWs::Close(close_code, err.to_string()))
                .await;
            return false;
        }
    };

    if let Err(err) = state
        .kernel
        .gateway()
        .handle_data_frame(session, frame)
        .await
    {
        send_stream_error(
            out_tx,
            codec,
            max_frame,
            err.code(),
            err.to_string(),
            err.is_retryable(),
        )
        .await;
        if matches!(err, KernelError::Unauthorized(_)) {
            let _ = out_tx.send(OutboundWs::Close(1008, err.to_string())).await;
            return false;
        }
    }
    true
}

async fn send_stream_error(
    out_tx: &mpsc::Sender<OutboundWs>,
    codec: CodecKind,
    max_frame: usize,
    code: &str,
    message: String,
    retryable: bool,
) {
    let err_frame = DataServerFrame::Stream {
        turn_id: 0,
        frame: StreamFrame::Error {
            code: code.to_owned(),
            message,
            retryable,
        },
    };
    if let Ok(encoded) = codec.encode_frame(&err_frame, max_frame) {
        let _ = out_tx.send(OutboundWs::Payload(encoded)).await;
    }
}
