// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Internal `BodyTransport` abstractions, connection handles, and shared `om-body/0-beta`
//! handshake negotiation helpers shared by `ReverseWsTransport`, `ForwardWsTransport`, and
//! `StdioTransport`.

pub(crate) mod frame;
pub(crate) mod stdio;
pub(crate) mod ws_client;
pub(crate) mod ws_server;

use std::sync::atomic::{AtomicU64, Ordering};

use sdk::CancelToken;
use tokio::sync::mpsc;

use crate::body::transport::frame::DecodedMediaFrame;
use crate::contract::{
    BODY_PROTOCOL_VERSION, BodyActivityEvent, BodyControlCommand, BodyControlMode, BodyEvent,
    BodyExecuteAck, BodyHandshake, BodyHandshakeAck, BodyInvokeToolCommand, BodyOutboundEnvelope,
    BodyPerceptionFrame, BodySenseRequest, BodyToolCancelCommand, BodyToolProgress, BodyToolResult,
    EmbodiedError, Result, validate_body_handshake,
};

/// Monotonic connection ID generator preventing stale disconnect races across rapid reconnects.
static NEXT_CONNECTION_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_connection_id() -> u64 {
    NEXT_CONNECTION_ID.fetch_add(1, Ordering::Relaxed)
}

/// Outbound command handle for one live Body transport connection.
#[derive(Clone)]
pub(crate) struct BodyConnectionHandle {
    body_id: String,
    connection_id: u64,
    tx: mpsc::Sender<BodyOutboundEnvelope>,
    cancel: CancelToken,
}

impl std::fmt::Debug for BodyConnectionHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BodyConnectionHandle")
            .field("body_id", &self.body_id)
            .field("connection_id", &self.connection_id)
            .finish_non_exhaustive()
    }
}

impl BodyConnectionHandle {
    #[must_use]
    pub(crate) const fn new(
        body_id: String,
        connection_id: u64,
        tx: mpsc::Sender<BodyOutboundEnvelope>,
        cancel: CancelToken,
    ) -> Self {
        Self {
            body_id,
            connection_id,
            tx,
            cancel,
        }
    }

    /// Returns the monotonic transport connection ID owned by this handle.
    #[inline]
    #[must_use]
    pub(crate) const fn connection_id(&self) -> u64 {
        self.connection_id
    }

    /// Sends an arbitrary [`BodyOutboundEnvelope`] to the connected Body.
    pub(crate) async fn send(&self, env: BodyOutboundEnvelope) -> Result<()> {
        self.tx.send(env).await.map_err(|_| {
            EmbodiedError::TemporarilyUnavailable(format!(
                "body '{}' transport closed",
                self.body_id
            ))
        })
    }

    /// Wait for queue capacity before the session's final synchronous dispatch check.
    pub(crate) async fn reserve_command(&self) -> Result<mpsc::Permit<'_, BodyOutboundEnvelope>> {
        self.tx.reserve().await.map_err(|_| {
            EmbodiedError::TemporarilyUnavailable(format!(
                "body '{}' transport closed",
                self.body_id
            ))
        })
    }

    /// Sends a `body.control` command.
    pub(crate) async fn control(&self, cmd: BodyControlCommand) -> Result<()> {
        self.send(BodyOutboundEnvelope::Control(cmd)).await
    }

    /// Sends a pull `body.sense` request.
    pub(crate) async fn sense(&self, req: BodySenseRequest) -> Result<()> {
        self.send(BodyOutboundEnvelope::Sense(req)).await
    }

    /// Sends a System-2 `body.invoke_tool` request.
    pub(crate) async fn invoke_tool(&self, cmd: BodyInvokeToolCommand) -> Result<()> {
        self.send(BodyOutboundEnvelope::InvokeTool(cmd)).await
    }

    /// Sends cooperative cancellation for an in-flight tool call.
    pub(crate) async fn cancel_tool(&self, cmd: BodyToolCancelCommand) -> Result<()> {
        self.send(BodyOutboundEnvelope::ToolCancel(cmd)).await
    }

    /// Best-effort non-blocking sideband `body.activity` push (never back-pressures `SignalBus`).
    pub(crate) fn try_send_activity(&self, event: BodyActivityEvent) {
        let _ = self.tx.try_send(BodyOutboundEnvelope::Activity(event));
    }

    /// Actively closes this Body transport connection.
    pub(crate) fn close(&self) {
        self.cancel.cancel();
    }
}

/// Inbound events emitted by all Body transports (`ReverseWs`, `ForwardWs`, `Stdio`).
///
/// Every variant carries its authenticated `(body_id, connection_id)` so stale connections and
/// cross-Body messages can never spoof RPC replies or pollute active session state.
#[derive(Debug)]
pub(crate) enum BodyTransportEvent {
    /// Body authenticated and completed `body.handshake`.
    Connected {
        body_id: String,
        connection_id: u64,
        handshake: Box<BodyHandshake>,
        handle: BodyConnectionHandle,
    },
    /// Monotonic atomic same-tick perception frame pushed by Body.
    Perception {
        body_id: String,
        connection_id: u64,
        frame: Box<BodyPerceptionFrame>,
    },
    /// Zero-Base64 binary `OMBF` media frame cached for correlation by `frame_id`.
    MediaFrame {
        body_id: String,
        connection_id: u64,
        frame: DecodedMediaFrame,
    },
    /// Response to an on-demand `body.sense` request.
    SenseResult {
        body_id: String,
        connection_id: u64,
        request_id: String,
        perception: Box<BodyPerceptionFrame>,
    },
    /// Authority after applying control.
    ControlAck {
        body_id: String,
        connection_id: u64,
        directive_revision: u64,
        control_revision: u64,
        mode: BodyControlMode,
        held: bool,
    },
    /// Execution ack returned by Body's local S0 layer.
    ExecuteAck {
        body_id: String,
        connection_id: u64,
        ack: BodyExecuteAck,
    },
    /// Liveness progress heartbeat for an in-flight `body.invoke_tool`.
    ToolProgress {
        body_id: String,
        connection_id: u64,
        progress: BodyToolProgress,
    },
    /// Completion of `body.invoke_tool`.
    ToolResult {
        body_id: String,
        connection_id: u64,
        result: BodyToolResult,
    },
    /// Asynchronous hard event (`Dialogue`, `Emergency`, `Alert`, `HumanTakeover`, `SafetyLockChanged`, `ExecutionStuck`).
    Event {
        body_id: String,
        connection_id: u64,
        event: BodyEvent,
    },
    /// Transport disconnected cleanly or on error.
    Disconnected {
        body_id: String,
        connection_id: u64,
        reason: String,
    },
}

/// Validates an incoming `body.handshake` against `expected_body_id` and runtime caps, returning
/// the negotiated [`BodyHandshakeAck`].
pub(crate) fn negotiate_handshake(
    handshake: &BodyHandshake,
    expected_body_id: &str,
    max_tools_per_body: usize,
    max_rate_hz_cap: u32,
) -> Result<BodyHandshakeAck> {
    if handshake.body_id != expected_body_id {
        return Err(EmbodiedError::Unauthorized(format!(
            "handshake body_id '{}' does not match authenticated body '{expected_body_id}'",
            handshake.body_id
        )));
    }
    validate_body_handshake(handshake, max_tools_per_body)?;

    let negotiated_max_rate_hz = handshake.max_rate_hz.clamp(1, max_rate_hz_cap.max(1));
    let negotiated_media_streams: Vec<String> = handshake
        .media_streams
        .iter()
        .map(|s| s.stream_id.clone())
        .collect();
    let heartbeat_ms = handshake
        .watchdog_ms
        .map_or(5_000, |w| (w / 3).clamp(250, 10_000));

    Ok(BodyHandshakeAck {
        protocol_version: BODY_PROTOCOL_VERSION.to_owned(),
        body_id: handshake.body_id.clone(),
        negotiated_media_streams,
        negotiated_max_rate_hz,
        heartbeat_ms,
    })
}
