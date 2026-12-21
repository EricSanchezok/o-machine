// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::harness::{Phone, Relay, TestResult};
use om_ext_push::{
    crypto::Secret,
    relay::{self, Outcome},
};
use rusqlite::Connection;

// Seed the counters through one real request, then drive just the boundary
// transitions. Each check inspects the durable cost seen by the next caller.
#[tokio::test]
async fn rejected_requests_never_debit_another_admission_budget() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("relay.db");
    let relay = Relay::open(&path, &Secret::generate()).await?;
    Phone::new().start(&relay).await?;
    let db = Connection::open(&path)?;
    let endpoint = format!("{}{}", relay.origin, relay::VERIFY_PATH);
    for (full, untouched, limit) in [("peer.*", "global", 360), ("global", "peer.*", 3000)] {
        saturate(&db, full, limit)?;
        let response = relay
            .loopback
            .post(&endpoint)
            .json(&Phone::new().grant)
            .send()
            .await?;
        assert_eq!(response.status(), 429);
        assert_eq!(used(&db, untouched)?, 1, "{untouched}");
    }
    Ok(())
}

#[tokio::test]
async fn refused_challenges_do_not_consume_other_recipients_or_future_windows() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("relay.db");
    let relay = Relay::open(&path, &Secret::generate()).await?;
    Phone::new().start(&relay).await?;
    let db = Connection::open(&path)?;
    for (full, untouched, limit) in [
        ("address.*", "enrollment", 4),
        ("enrollment", "address.*", 180),
    ] {
        saturate(&db, full, limit)?;
        let response = relay
            .post(relay::CHALLENGE_PATH, &Phone::new().request())
            .await?;
        assert_eq!(response.outcome, Outcome::Retryable);
        assert_eq!(used(&db, untouched)?, 1, "{untouched}");
    }
    Ok(())
}

fn saturate(db: &Connection, scope: &str, limit: i64) -> rusqlite::Result<()> {
    let changed = db.execute(
        "UPDATE limits SET used=CASE WHEN scope GLOB ?1 THEN ?2 ELSE 1 END",
        rusqlite::params![scope, limit],
    )?;
    assert_eq!(changed, 4);
    Ok(())
}

fn used(db: &Connection, scope: &str) -> rusqlite::Result<i64> {
    db.query_row(
        "SELECT used FROM limits WHERE scope GLOB ?1",
        [scope],
        |row| row.get(0),
    )
}
