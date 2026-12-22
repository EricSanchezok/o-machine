// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Proof of possession requires both the pending administrator secret and the
//! unpredictable challenge delivered to the platform address.

use super::{DbResult, Limit, Store, active_until, charge_limits, verifies};
use om_ext_push::{
    crypto::{Fingerprint, OpaqueId, Secret},
    relay::{
        Address, CHALLENGE_LIFETIME_MS, ChallengeRequest, ConfirmRequest, Grant, Language, Outcome,
        Provider, ROUTE_LIFETIME_MS, Response, RevokeRequest,
    },
};
use rusqlite::{OptionalExtension as _, params};

impl Store {
    pub(crate) async fn begin(
        &self,
        request: &ChallengeRequest,
        challenge: &Secret,
        peer: std::net::IpAddr,
        now: i64,
    ) -> DbResult<Outcome> {
        let address = self.sealer.seal(request.registration, &request.address)?;
        let recipient = self
            .sealer
            .rate_key(&canonical_recipient(&request.address))?;
        let peer_key = self.sealer.peer_key(peer)?;
        let administrator = request.administrator.encoded();
        let sender = request.sender.encoded();
        let challenge = challenge.fingerprint().encoded();
        let registration = request.registration.encoded();
        let language = match request.language {
            Language::En => "en",
            Language::ZhHans => "zh",
        };
        let expires_at = now.saturating_add(CHALLENGE_LIFETIME_MS);
        self.transaction(move |db, _| {
            // An immediate transaction keeps this check valid through insertion.
            let registered: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM routes WHERE registration=?1)",
                [&registration],
                |row| row.get(0),
            )?;
            if registered {
                return Ok(Outcome::Denied);
            }
            if !charge_limits(
                db,
                now,
                &[
                    Limit {
                        scope: &format!("address.{recipient}"),
                        window_ms: 900_000,
                        capacity: 4,
                    },
                    Limit {
                        scope: &format!("enrollment-peer.{peer_key}"),
                        window_ms: 60_000,
                        capacity: 30,
                    },
                    Limit {
                        scope: "enrollment",
                        window_ms: 60_000,
                        capacity: 180,
                    },
                ],
            )? {
                return Ok(Outcome::Retryable);
            }
            db.execute(
                "INSERT INTO routes(registration, administrator, sender, challenge,
                    address, language, expires_at_ms)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    registration,
                    administrator,
                    sender,
                    challenge,
                    address,
                    language,
                    expires_at
                ],
            )?;
            Ok(Outcome::Accepted)
        })
        .await
    }

    pub(crate) async fn discard_pending(
        &self,
        registration: OpaqueId,
        proof: Fingerprint,
    ) -> DbResult<()> {
        self.transaction(move |db, _| {
            db.execute(
                "DELETE FROM routes WHERE registration=?1 AND challenge=?2 AND confirmed_at_ms IS NULL",
                [registration.encoded(), proof.encoded()],
            )?;
            Ok(())
        })
        .await
    }

    pub(crate) async fn confirm(&self, request: ConfirmRequest, now: i64) -> DbResult<Response> {
        let registration = request.registration.encoded();
        self.transaction(move |db, _| {
            let row = db
                .query_row(
                    "SELECT administrator,challenge,confirmed_at_ms,expires_at_ms FROM routes
                 WHERE registration=?1 AND expires_at_ms>?2",
                    params![registration, now],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, Option<i64>>(2)?,
                            row.get::<_, i64>(3)?,
                        ))
                    },
                )
                .optional()?;
            let Some((admin, proof, confirmed, expires_at)) = row else {
                return Ok(Response::new(Outcome::Denied));
            };
            if !verifies(&request.administrator, &admin) || !verifies(&request.challenge, &proof) {
                return Ok(Response::new(Outcome::Denied));
            }
            if confirmed.is_some() {
                return Ok(Response::active(expires_at));
            }
            let expiry = now.saturating_add(ROUTE_LIFETIME_MS);
            db.execute(
                "UPDATE routes SET confirmed_at_ms=?2, expires_at_ms=?3 WHERE registration=?1",
                params![registration, now, expiry],
            )?;
            Ok(Response::active(expiry))
        })
        .await
    }

    pub(crate) async fn verify(&self, grant: Grant, now: i64) -> DbResult<Response> {
        self.transaction(move |db, _| {
            Ok(
                active_until(db, &grant.registration.encoded(), &grant.sender, now)?
                    .map_or_else(|| Response::new(Outcome::Denied), Response::active),
            )
        })
        .await
    }

    pub(crate) async fn revoke(&self, request: RevokeRequest) -> DbResult<Response> {
        self.transaction(move |db, _| {
            let id = request.registration.encoded();
            let stored = db
                .query_row(
                    "SELECT administrator FROM routes WHERE registration=?1",
                    [&id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            // Revocation is idempotent. The response cannot be used to list registered devices.
            if stored
                .as_deref()
                .is_some_and(|value| verifies(&request.administrator, value))
            {
                db.execute("DELETE FROM routes WHERE registration=?1", [id])?;
            }
            Ok(Response::new(Outcome::Accepted))
        })
        .await
    }
}

fn canonical_recipient(address: &Address) -> String {
    let provider = match address.provider {
        Provider::Apns => "apns",
        Provider::Fcm => "fcm",
        Provider::Huawei => "huawei",
        Provider::Xiaomi => "xiaomi",
        Provider::Honor => "honor",
        Provider::Oppo => "oppo",
        Provider::Vivo => "vivo",
        Provider::UnifiedPush => "unified_push",
    };
    if address.provider == Provider::Apns {
        format!("{provider}:{}", address.token.to_ascii_lowercase())
    } else {
        format!("{provider}:{}", address.token)
    }
}
