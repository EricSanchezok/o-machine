// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A visible renderer owns one link. No ticket table, background renewer or replay on reconnect.

use super::{RuntimeError, RuntimeResult, SessionHandle, blob::validate_blob_path};
use crate::RoamieError;
use proto::{
    BlobId,
    control::{
        BlobDisposition, BlobPresignReceipt, DEFAULT_BLOB_PRESIGN_TTL_SECS,
        MAX_BLOB_PRESIGN_TTL_SECS, MIN_BLOB_PRESIGN_TTL_SECS,
    },
};
use std::{
    fmt,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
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
}

impl fmt::Debug for MediaLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MediaLink")
            .field("disposition", &self.disposition)
            .finish_non_exhaustive()
    }
}

fn unix_ms() -> RuntimeResult<i64> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| RuntimeError::RuntimeUnavailable)?;
    i64::try_from(now.as_millis()).map_err(|_| RuntimeError::RuntimeUnavailable)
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
        self.control(move |client| async move {
            let started = Instant::now();
            let receipt = client
                .blobs()
                .presign(blob, Some(lifetime_secs), disposition)
                .await?;
            let endpoint = client.active_endpoint();
            if !sdk::is_secure_or_loopback_endpoint(&endpoint)
                || !matches_request(&receipt, blob, disposition)
            {
                return Err(RuntimeError::Protocol);
            }
            // The server can shorten a ticket to the remaining bearer lifetime.
            // Neither a slow response nor a device clock behind the server may extend it.
            let remaining = receipt.expires_at_ms.saturating_sub(unix_ms()?);
            let duration = Duration::from_millis(u64::try_from(remaining).unwrap_or_default())
                .min(Duration::from_secs(lifetime_secs).saturating_sub(started.elapsed()));
            if duration < Duration::from_millis(250) {
                return Err(RuntimeError::TimedOut);
            }
            Ok(Ticket {
                url: Zeroizing::new(format!("{endpoint}{}", receipt.url_path)),
                expires_at_ms: receipt.expires_at_ms,
                renew_at: Instant::now() + duration - duration / 5,
            })
        })
        .await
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
        if Instant::now() >= self.ticket.renew_at || unix_ms()? >= self.ticket.expires_at_ms {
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
