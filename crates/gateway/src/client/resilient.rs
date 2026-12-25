// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared client WebSocket failover dialer and resilient reconnect loop primitives shared
//! symmetrically by [`super::data`], [`super::extension`], and [`super::signal`].

use std::time::Duration;

use proto::cancel::CancelToken;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::sync::mpsc;

use super::ClientConfig;
use super::endpoints::EndpointPool;
use super::ws::ClientWsSession;
use crate::error::{GatewayError, Result};

/// Minimum session lifetime before a disconnect resets the reconnect backoff counter.
pub(super) const HEALTHY_SESSION_MIN_DURATION: Duration = Duration::from_secs(5);

/// Normalized termination outcome of a single resilient WebSocket session.
pub(super) struct SessionOutcome {
    pub(super) reason: String,
    pub(super) retryable: bool,
    pub(super) healthy: bool,
}

impl SessionOutcome {
    pub(super) fn shutdown(reason: impl Into<String>, healthy: bool) -> Self {
        Self {
            reason: reason.into(),
            retryable: false,
            healthy,
        }
    }

    pub(super) fn from_error(
        err: &GatewayError,
        received_any: bool,
        connected_at: tokio::time::Instant,
    ) -> Self {
        Self {
            reason: err.to_string(),
            retryable: err.is_retryable(),
            healthy: received_any || connected_at.elapsed() >= HEALTHY_SESSION_MIN_DURATION,
        }
    }

    pub(super) fn ended(received_any: bool, connected_at: tokio::time::Instant) -> Self {
        Self {
            reason: "connection ended".to_owned(),
            retryable: true,
            healthy: received_any || connected_at.elapsed() >= HEALTHY_SESSION_MIN_DURATION,
        }
    }
}

/// Opens a verified WebSocket connection to `path_and_query`, automatically failing over across
/// candidate endpoints on identity mismatch or retryable transport failures.
pub(super) async fn connect_ws_with_failover<Out, In>(
    config: &ClientConfig,
    endpoints: &EndpointPool,
    path_and_query: &str,
) -> Result<ClientWsSession<Out, In>>
where
    Out: Serialize,
    In: DeserializeOwned + Send + 'static,
{
    let active = endpoints
        .ensure_verified_active(config.expected_machine_id.as_ref(), config.connect_timeout)
        .await?;
    match ClientWsSession::connect(config, endpoints.transport(), &active, path_and_query).await {
        Ok(ws) => Ok(ws),
        Err(err) => {
            let is_identity_err = matches!(
                err,
                GatewayError::IdentityMismatch { .. } | GatewayError::IdentityVerification(_)
            );
            if is_identity_err {
                endpoints.invalidate_verified();
            }
            if endpoints.len() > 1 && (is_identity_err || err.is_retryable()) {
                let best = endpoints
                    .probe_and_select(
                        config.expected_machine_id.as_ref(),
                        config.connect_timeout,
                        None,
                    )
                    .await?;
                ClientWsSession::connect(config, endpoints.transport(), &best, path_and_query).await
            } else {
                Err(err)
            }
        }
    }
}

/// Sends a lifecycle or frame event to the caller channel unless `shutdown` is cancelled.
pub(super) async fn send_event_cancellable<E>(
    events_tx: &mpsc::Sender<E>,
    event: E,
    shutdown: &CancelToken,
) -> std::result::Result<(), ()> {
    match shutdown.run_until_cancelled(events_tx.send(event)).await {
        Some(Ok(())) => Ok(()),
        Some(Err(_)) | None => Err(()),
    }
}

/// Delivers a disconnect event and sleeps for `delay` if reconnecting, returning `true` iff the
/// reconnect loop should proceed to the next attempt.
pub(super) async fn notify_disconnect_and_wait<E, F>(
    events_tx: &mpsc::Sender<E>,
    error: String,
    delay: Option<Duration>,
    shutdown: &CancelToken,
    make_event: F,
) -> bool
where
    F: FnOnce(String, bool) -> E,
{
    let will_retry = delay.is_some();
    if send_event_cancellable(events_tx, make_event(error, will_retry), shutdown)
        .await
        .is_err()
    {
        return false;
    }
    let Some(wait) = delay else {
        return false;
    };
    shutdown
        .run_until_cancelled(tokio::time::sleep(wait))
        .await
        .is_some()
}
