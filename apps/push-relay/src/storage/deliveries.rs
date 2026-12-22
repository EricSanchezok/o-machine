// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Reserve a delivery once before calling a provider. Only an explicit rejection
//! permits another attempt. A process exit leaves an unknown outcome.

use super::{DbResult, Store, StoreError, active_until, charge};
use om_ext_push::{
    crypto::{Hint, OpaqueId},
    relay::{Address, Language, MAX_SEND_LIFETIME_MS, Outcome, SendRequest},
};
use rusqlite::{Connection, OptionalExtension as _, params};

pub(crate) enum Decision {
    Send {
        address: Address,
        language: Language,
        attempt: OpaqueId,
    },
    Return(Outcome),
}

struct PreviousAttempt {
    outcome: Outcome,
    count: i64,
    retry_after: i64,
    expires_at: i64,
}

impl Store {
    pub(crate) async fn reserve(&self, request: &SendRequest, now: i64) -> DbResult<Decision> {
        let grant = request.grant.clone();
        let registration = grant.registration.encoded();
        let delivery = request.delivery.encoded();
        let expiry = request.expires_at_ms;
        let Ok(Hint::Notification {
            registration: target,
            ..
        }) = Hint::parse(&request.hint)
        else {
            return Ok(Decision::Return(Outcome::Rejected));
        };
        if expiry <= now
            || expiry > now.saturating_add(MAX_SEND_LIFETIME_MS + 30_000)
            || target != grant.registration
        {
            return Ok(Decision::Return(Outcome::Rejected));
        }
        self.transaction(move |db, sealer| {
            let Some(route_expiry) = active_until(db, &registration, &grant.sender, now)? else {
                return Ok(Decision::Return(Outcome::Denied));
            };
            if expiry > route_expiry {
                return Ok(Decision::Return(Outcome::Rejected));
            }
            let mut count = 1;
            if let Some(previous) = previous_attempt(db, &registration, &delivery)? {
                if previous.outcome != Outcome::Retryable || previous.retry_after > now {
                    return Ok(Decision::Return(previous.outcome));
                }
                if previous.count >= 4 || previous.expires_at != expiry {
                    return Ok(Decision::Return(Outcome::Rejected));
                }
                count = previous.count + 1;
            }
            if !charge(db, &format!("send.{registration}"), now, 60_000, 20)? {
                return Ok(Decision::Return(Outcome::Retryable));
            }
            let (sealed, locale): (Vec<u8>, String) = db.query_row(
                "SELECT address, language FROM routes WHERE registration=?1",
                [&registration],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            let address = sealer.open(grant.registration, &sealed)?;
            let language = match locale.as_str() {
                "en" => Language::En,
                "zh" => Language::ZhHans,
                _ => return Err(StoreError),
            };
            let attempt = OpaqueId::random();
            let unknown = serde_json::to_string(&Outcome::Unknown).map_err(|_| StoreError)?;
            let retry_after = now.saturating_add(1_500);
            db.execute(
                "INSERT INTO deliveries(registration, delivery, outcome, attempt_id,
                    attempts, retry_after_ms, expires_at_ms)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(registration, delivery) DO UPDATE SET
                    outcome=excluded.outcome, attempt_id=excluded.attempt_id,
                    attempts=excluded.attempts, retry_after_ms=excluded.retry_after_ms",
                params![
                    registration,
                    delivery,
                    unknown,
                    attempt.encoded(),
                    count,
                    retry_after,
                    expiry
                ],
            )?;
            Ok(Decision::Send {
                address,
                language,
                attempt,
            })
        })
        .await
    }

    /// Compare the attempt ID as well as the client-supplied IDs. A late invalid
    /// address response may never delete a replacement route.
    pub(crate) async fn finish(
        &self,
        registration: OpaqueId,
        delivery: OpaqueId,
        attempt: OpaqueId,
        result: Outcome,
    ) -> DbResult<()> {
        self.transaction(move |db, _| {
            let registration = registration.encoded();
            let outcome = serde_json::to_string(&result).map_err(|_| StoreError)?;
            let updated = db.execute(
                "UPDATE deliveries SET outcome=?1
                 WHERE registration=?2 AND delivery=?3 AND attempt_id=?4",
                params![outcome, registration, delivery.encoded(), attempt.encoded()],
            )?;
            if updated == 1 && result == Outcome::InvalidAddress {
                db.execute("DELETE FROM routes WHERE registration=?1", [registration])?;
            }
            Ok(())
        })
        .await
    }
}

fn previous_attempt(
    db: &Connection,
    registration: &str,
    delivery: &str,
) -> DbResult<Option<PreviousAttempt>> {
    let row = db
        .query_row(
            "SELECT outcome, attempts, retry_after_ms, expires_at_ms FROM deliveries
         WHERE registration=?1 AND delivery=?2",
            params![registration, delivery],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                ))
            },
        )
        .optional()?;
    let Some((outcome, count, retry_after, expires_at)) = row else {
        return Ok(None);
    };
    Ok(Some(PreviousAttempt {
        outcome: serde_json::from_str(&outcome).map_err(|_| StoreError)?,
        count,
        retry_after,
        expires_at,
    }))
}
