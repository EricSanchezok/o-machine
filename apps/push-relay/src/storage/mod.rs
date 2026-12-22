// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Durable authorization and idempotency. All decisions that precede a network
//! request commit in one immediate transaction. No transaction spans network I/O.

mod deliveries;
mod enrollment;
mod sealer;

use om_ext_push::crypto::{Fingerprint, Secret};
use rusqlite::{Connection, OptionalExtension as _, Transaction, TransactionBehavior, params};
use std::{path::Path, sync::Arc, time::Duration};
use tokio_rusqlite::Connection as Database;

pub(crate) use deliveries::Decision;
use sealer::Sealer;

#[derive(Debug, thiserror::Error)]
#[error("Relay database is unavailable or its key does not match")]
pub struct StoreError;

impl From<rusqlite::Error> for StoreError {
    fn from(_: rusqlite::Error) -> Self {
        Self
    }
}

type DbResult<T> = Result<T, StoreError>;

#[derive(Clone)]
pub struct Store {
    db: Database,
    sealer: Arc<Sealer>,
}

impl Store {
    pub async fn open(path: &Path, key: &Secret) -> DbResult<Self> {
        let sealer = Arc::new(Sealer::new(key)?);
        let db = Database::open(path).await?;
        let verifier = sealer.verifier().to_owned();
        db.call(move |connection| initialize(connection, &verifier))
            .await
            .map_err(|_| StoreError)?;
        Ok(Self { db, sealer })
    }

    async fn transaction<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&mut Transaction<'_>, &Sealer) -> DbResult<T> + Send + 'static,
    ) -> DbResult<T> {
        let sealer = self.sealer.clone();
        self.db
            .call(move |conn| -> DbResult<T> {
                let mut tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let result = operation(&mut tx, &sealer)?;
                tx.commit()?;
                Ok(result)
            })
            .await
            .map_err(|_| StoreError)
    }

    pub(crate) async fn admit(&self, peer: std::net::IpAddr, now: i64) -> DbResult<bool> {
        self.transaction(move |db, key| {
            db.execute("DELETE FROM limits WHERE resets_at_ms<=?1", [now])?;
            let scope = format!("peer.{}", key.peer_key(peer)?);
            charge_limits(
                db,
                now,
                &[
                    Limit {
                        scope: &scope,
                        window_ms: 60_000,
                        capacity: 360,
                    },
                    Limit {
                        scope: "global",
                        window_ms: 60_000,
                        capacity: 3000,
                    },
                ],
            )
        })
        .await
    }

    pub async fn prune(&self, now: i64) -> DbResult<()> {
        self.transaction(move |db, _| {
            db.execute(
                "DELETE FROM deliveries WHERE expires_at_ms<=?1",
                [now.saturating_sub(86_400_000)],
            )?;
            db.execute("DELETE FROM limits WHERE resets_at_ms<=?1", [now])?;
            db.execute("DELETE FROM routes WHERE expires_at_ms<=?1", [now])?;
            Ok(())
        })
        .await
    }
}

fn initialize(connection: &mut Connection, verifier: &str) -> DbResult<()> {
    connection.busy_timeout(Duration::from_secs(3))?;
    connection.execute_batch(
        "PRAGMA foreign_keys=ON;
         PRAGMA trusted_schema=OFF;
         PRAGMA synchronous=FULL;
         PRAGMA journal_mode=WAL;",
    )?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = transaction.pragma_query_value(None, "user_version", |row| row.get(0))?;
    match version {
        0 => {
            transaction.execute_batch(include_str!("schema.sql"))?;
            transaction.execute(
                "INSERT INTO relay_metadata(id, storage_key_verifier) VALUES(1, ?1)",
                [verifier],
            )?;
            transaction.pragma_update(None, "user_version", 1)?;
        }
        1 => {}
        _ => return Err(StoreError),
    }
    let stored: String = transaction.query_row(
        "SELECT storage_key_verifier FROM relay_metadata WHERE id=1",
        [],
        |row| row.get(0),
    )?;
    if stored != verifier {
        return Err(StoreError);
    }
    transaction.commit()?;
    Ok(())
}

struct Limit<'a> {
    scope: &'a str,
    window_ms: i64,
    capacity: i64,
}

// Normal refusals commit the outer transaction. Roll back the whole reservation
// if any one budget is exhausted, regardless of the order of the checks.
fn charge_limits(
    transaction: &mut Transaction<'_>,
    now: i64,
    limits: &[Limit<'_>],
) -> DbResult<bool> {
    let mut reservation = transaction.savepoint()?;
    for limit in limits {
        if !charge(
            &reservation,
            limit.scope,
            now,
            limit.window_ms,
            limit.capacity,
        )? {
            reservation.rollback()?;
            return Ok(false);
        }
    }
    reservation.commit()?;
    Ok(true)
}

fn charge(db: &Connection, scope: &str, now: i64, window_ms: i64, limit: i64) -> DbResult<bool> {
    let result = db.execute(
        "INSERT INTO limits(scope,used,resets_at_ms) VALUES(?1,1,?2)
         ON CONFLICT(scope) DO UPDATE SET
            used=CASE WHEN resets_at_ms<=?3 THEN 1 ELSE used+1 END,
            resets_at_ms=CASE WHEN resets_at_ms<=?3 THEN ?2 ELSE resets_at_ms END
         WHERE used<?4 OR resets_at_ms<=?3",
        params![scope, now.saturating_add(window_ms), now, limit],
    )?;
    Ok(result == 1)
}

fn verifies(key: &Secret, stored: &str) -> bool {
    serde_json::from_value::<Fingerprint>(stored.into()).is_ok_and(|stored| key.matches(&stored))
}

fn active_until(
    db: &Connection,
    registration: &str,
    sender: &Secret,
    now: i64,
) -> DbResult<Option<i64>> {
    let row = db
        .query_row(
            "SELECT sender, expires_at_ms FROM routes
         WHERE registration=?1 AND confirmed_at_ms IS NOT NULL AND expires_at_ms>?2",
            params![registration, now],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        )
        .optional()?;
    Ok(row.and_then(|(verifier, expiry)| verifies(sender, &verifier).then_some(expiry)))
}
