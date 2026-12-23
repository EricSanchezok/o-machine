// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Startup negotiation only. Catalog reads and tool calls never enter this path.

use std::time::Duration;

use rmcp::model::ProtocolVersion;
use rmcp::service::{
    ClientInitializeError, ClientLifecycleMode, RoleClient, RunningService,
    serve_client_with_lifecycle,
};
use rmcp::transport::streamable_http_client::{
    StreamableHttpClient, StreamableHttpClientTransport, StreamableHttpClientTransportConfig,
    StreamableHttpError,
};
use sdk::CancelToken;
use tokio::time::Instant;

use crate::bridge::McpClientHandler;

pub(super) enum HandshakeOutcome {
    Connected(RunningService<RoleClient, McpClientHandler>),
    Failed(Box<ClientInitializeError>),
    TimedOut,
    Cancelled,
}

pub(super) fn auto_lifecycle_mode() -> ClientLifecycleMode {
    ClientLifecycleMode::Auto {
        preferred_versions: vec![ProtocolVersion::V_2026_07_28],
        legacy_version: Some(ProtocolVersion::LATEST_WITH_INITIALIZE),
    }
}

pub(super) async fn serve_mcp_client<T, E, A>(
    shutdown: &CancelToken,
    deadline: Instant,
    handler: McpClientHandler,
    transport: T,
    lifecycle: ClientLifecycleMode,
) -> HandshakeOutcome
where
    T: rmcp::transport::IntoTransport<RoleClient, E, A>,
    E: std::error::Error + Send + Sync + 'static,
{
    if Instant::now() >= deadline {
        return HandshakeOutcome::TimedOut;
    }
    match shutdown
        .run_until_cancelled(tokio::time::timeout_at(
            deadline,
            serve_client_with_lifecycle(handler, transport, lifecycle),
        ))
        .await
    {
        Some(Ok(Ok(running))) => HandshakeOutcome::Connected(running),
        Some(Ok(Err(err))) => HandshakeOutcome::Failed(Box::new(err)),
        Some(Err(_)) => HandshakeOutcome::TimedOut,
        None => HandshakeOutcome::Cancelled,
    }
}

pub(super) fn format_client_initialize_error(err: &ClientInitializeError) -> String {
    match err {
        ClientInitializeError::LegacyFallbackFailed { discover, fallback } => format!(
            "server/discover failed ({}); legacy initialize fallback also failed ({})",
            format_client_initialize_error(discover),
            format_client_initialize_error(fallback),
        ),
        other => other.to_string(),
    }
}

pub(super) async fn negotiate_http<C: StreamableHttpClient>(
    shutdown: &CancelToken,
    handshake_timeout: Duration,
    handler: McpClientHandler,
    client: C,
    config: StreamableHttpClientTransportConfig,
) -> HandshakeOutcome {
    let deadline = Instant::now() + handshake_timeout;
    let transport = StreamableHttpClientTransport::with_client(client.clone(), config.clone());
    let discover = match serve_mcp_client(
        shutdown,
        deadline,
        handler.clone(),
        transport,
        auto_lifecycle_mode(),
    )
    .await
    {
        HandshakeOutcome::Failed(err) => {
            let Some(status) = rejected_discovery_status::<C>(&err) else {
                return HandshakeOutcome::Failed(err);
            };
            tracing::debug!(
                status,
                "MCP discovery rejected, attempting legacy initialization"
            );
            err
        }
        outcome => return outcome,
    };

    // A failed HTTP send terminates the rmcp worker. Reuse the authenticated
    // client but start a fresh transport within the same handshake deadline.
    let transport = StreamableHttpClientTransport::with_client(client, config);
    match serve_mcp_client(
        shutdown,
        deadline,
        handler,
        transport,
        ClientLifecycleMode::Initialize,
    )
    .await
    {
        HandshakeOutcome::Failed(fallback) => {
            HandshakeOutcome::Failed(Box::new(ClientInitializeError::LegacyFallbackFailed {
                discover,
                fallback,
            }))
        }
        outcome => outcome,
    }
}

fn rejected_discovery_status<C: StreamableHttpClient>(err: &ClientInitializeError) -> Option<u16> {
    let ClientInitializeError::TransportError { error, context } = err else {
        return None;
    };
    // rmcp exposes the startup phase as a context field. Match it exactly so
    // an SDK change or an error from its own initialize fallback fails closed.
    if context != "send discover request" {
        return None;
    }
    let StreamableHttpError::HttpStatus(response) = error
        .error
        .downcast_ref::<StreamableHttpError<C::Error>>()?
    else {
        return None;
    };
    (matches!(response.status, 500 | 501) && response.retry_after.is_none())
        .then_some(response.status)
}
