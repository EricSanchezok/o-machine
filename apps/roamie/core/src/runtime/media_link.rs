// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A visible renderer owns one link. No ticket table, background renewer or replay on reconnect.

use super::{
    RuntimeError, RuntimeResult, SessionHandle,
    blob::validate_blob_path,
    control::RequestClass,
    server_clock::{ClockSample, ServerClock},
};
use crate::RoamieError;
use proto::{
    BlobId,
    control::{
        BlobDisposition, BlobPresignReceipt, DEFAULT_BLOB_PRESIGN_TTL_SECS,
        MAX_BLOB_PRESIGN_TTL_SECS, MIN_BLOB_PRESIGN_TTL_SECS,
    },
};
use std::{fmt, sync::Arc, time::Duration};
use tokio::time::Instant;
use zeroize::Zeroizing;

pub struct MediaLink {
    session: SessionHandle,
    blob: BlobId,
    disposition: BlobDisposition,
    lifetime_secs: u64,
    ticket: Ticket,
}

struct Ticket {
    url: Zeroizing<String>,
    expires_at_ms: i64,
    renew_at: Instant,
    clock: ClockSample,
}

impl fmt::Debug for MediaLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MediaLink")
            .field("disposition", &self.disposition)
            .finish_non_exhaustive()
    }
}

impl SessionHandle {
    /// Request a renderer-scoped link. Use the protocol default lifetime unless explicitly set.
    pub async fn media_link(
        &self,
        blob: BlobId,
        disposition: BlobDisposition,
        lifetime_secs: Option<u64>,
    ) -> RuntimeResult<MediaLink> {
        validate_blob_path(&blob)?;
        let lifetime_secs = lifetime_secs.unwrap_or(DEFAULT_BLOB_PRESIGN_TTL_SECS);
        if !(MIN_BLOB_PRESIGN_TTL_SECS..=MAX_BLOB_PRESIGN_TTL_SECS).contains(&lifetime_secs) {
            return Err(RuntimeError::InvalidConfiguration);
        }
        let ticket = self.issue_ticket(&blob, disposition, lifetime_secs).await?;
        Ok(MediaLink {
            session: self.clone(),
            blob,
            disposition,
            lifetime_secs,
            ticket,
        })
    }

    async fn issue_ticket(
        &self,
        blob: &BlobId,
        disposition: BlobDisposition,
        lifetime_secs: u64,
    ) -> RuntimeResult<Ticket> {
        let ticket = self
            .control_with_admission(
                |_, link, _| {
                    Ok((
                        link.requests.reserve(RequestClass::Interactive)?,
                        Arc::clone(&link.server_clock),
                    ))
                },
                move |client, (_, clock)| {
                    Ticket::request(blob, disposition, lifetime_secs, client, Arc::clone(clock))
                },
            )
            .await?;
        // The final generation check can wait behind a local transaction.
        // Never hand a renderer a ticket that already needs replacing.
        if ticket.needs_renewal() {
            return Err(RuntimeError::TimedOut);
        }
        Ok(ticket)
    }
}

impl Ticket {
    async fn request(
        blob: &BlobId,
        disposition: BlobDisposition,
        lifetime_secs: u64,
        client: Arc<sdk::OMachineClient>,
        server_clock: Arc<ServerClock>,
    ) -> RuntimeResult<Self> {
        let endpoints = client.endpoints();
        if !endpoints.is_empty()
            && endpoints
                .iter()
                .all(|endpoint| proto::is_iroh_endpoint(endpoint))
        {
            return Err(RuntimeError::Protocol);
        }
        let started = Instant::now();
        let receipt = client
            .blobs()
            .presign(blob, Some(lifetime_secs), disposition)
            .await?;
        let endpoint = client.active_endpoint();
        let url = MediaLink::resolve_ticket_url(&endpoint, &receipt, blob, disposition)?;
        // A bearer can expire before the requested lifetime. Both limits apply.
        let clock = server_clock.sample(&client).await?;
        let duration = clock
            .remaining(receipt.expires_at_ms)
            .min(Duration::from_secs(lifetime_secs).saturating_sub(started.elapsed()));
        if !clock.continuous() || duration < Duration::from_millis(250) {
            return Err(RuntimeError::TimedOut);
        }
        Ok(Self {
            url: Zeroizing::new(url),
            expires_at_ms: receipt.expires_at_ms,
            renew_at: Instant::now() + duration - duration / 5,
            clock,
        })
    }

    fn needs_renewal(&self) -> bool {
        Instant::now() >= self.renew_at || !self.clock.continuous()
    }
}

fn matches_request(
    receipt: &BlobPresignReceipt,
    blob: &BlobId,
    disposition: BlobDisposition,
) -> bool {
    &receipt.id == blob
        && receipt.disposition == disposition
        && !receipt.ticket.is_empty()
        && receipt
            .ticket
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        && receipt.url_path == format!("/v1/blobs/{blob}?ticket={}", receipt.ticket)
}

impl MediaLink {
    /// Validate a presigned blob receipt against a direct HTTP(S) endpoint.
    ///
    /// Native OS media renderers cannot load `iroh://` endpoints directly; callers must
    /// fall back to authenticated streaming (`stream_viewer_original` / `stream_media`) over Iroh.
    pub fn resolve_ticket_url(
        endpoint: &str,
        receipt: &BlobPresignReceipt,
        blob: &BlobId,
        disposition: BlobDisposition,
    ) -> RuntimeResult<String> {
        let is_http = endpoint.split_once("://").is_some_and(|(scheme, _)| {
            scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http")
        });
        if !is_http
            || proto::is_iroh_endpoint(endpoint)
            || !sdk::is_secure_or_loopback_endpoint(endpoint)
            || !matches_request(receipt, blob, disposition)
        {
            return Err(RuntimeError::Protocol);
        }
        Ok(format!(
            "{}{}",
            endpoint.trim_end_matches('/'),
            receipt.url_path
        ))
    }

    /// Server Unix milliseconds for display. Use `current_url` for freshness.
    pub const fn expires_at_ms(&self) -> i64 {
        self.ticket.expires_at_ms
    }

    /// Resolve on demand, renewing near expiry. Keep this URL in the native renderer only.
    pub async fn current_url(&mut self) -> RuntimeResult<&str> {
        self.session
            .call(|session, _| {
                session
                    .stored
                    .chat()?
                    .environment()
                    .require_delivery_connection()?;
                Ok(())
            })
            .await?;
        if self.ticket.needs_renewal() {
            return self.refresh().await;
        }
        Ok(&self.ticket.url)
    }

    /// Await the next URL while visible. Dropping this future stops the timer.
    pub async fn renewed_url(&mut self) -> RuntimeResult<&str> {
        let cancelled = self
            .session
            .call(|session, _| {
                session
                    .stored
                    .chat()?
                    .environment()
                    .require_delivery_connection()?;
                Ok(session
                    .transport
                    .as_ref()
                    .ok_or(RuntimeError::Interrupted)?
                    .cancelled
                    .clone())
            })
            .await?;
        if self.ticket.needs_renewal() {
            return self.refresh().await;
        }
        tokio::select! {
            biased;
            () = cancelled.cancelled() => return Err(RoamieError::StaleSession.into()),
            () = tokio::time::sleep_until(self.ticket.renew_at) => {}
        }
        self.refresh().await
    }

    /// Replace an early refusal without interpreting a renderer error as bearer revocation.
    pub async fn refresh(&mut self) -> RuntimeResult<&str> {
        // A failed replacement must not make a rejected ticket eligible for reuse.
        self.ticket.renew_at = Instant::now();
        self.ticket = self
            .session
            .issue_ticket(&self.blob, self.disposition, self.lifetime_secs)
            .await?;
        Ok(&self.ticket.url)
    }
}
