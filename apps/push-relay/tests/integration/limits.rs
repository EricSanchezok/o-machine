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
    let quotas = [
        ("address.*", 4),
        ("enrollment-peer.*", 30),
        ("enrollment", 180),
    ];
    for (full, limit) in quotas {
        saturate(&db, full, limit)?;
        let response: relay::Response = relay
            .loopback
            .post(format!("{}{}", relay.origin, relay::CHALLENGE_PATH))
            .header("X-Forwarded-For", "192.0.2.7")
            .json(&Phone::new().request())
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(response.outcome, Outcome::Retryable);
        for (scope, capacity) in quotas {
            assert_eq!(
                used(&db, scope)?,
                if scope == full { capacity } else { 1 },
                "{scope}"
            );
        }
        assert!(relay.sender.received.lock().await.is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn conflicting_registration_does_not_spend_another_challenge() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("relay.db");
    let relay = Relay::open(&path, &Secret::generate()).await?;
    let phone = Phone::new();
    let confirm = phone.start(&relay).await?;
    let response = relay.post(relay::CHALLENGE_PATH, &phone.request()).await?;
    assert_eq!(response.outcome, Outcome::Denied);
    assert!(relay.sender.received.lock().await.is_empty());
    let db = Connection::open(&path)?;
    for scope in ["address.*", "enrollment", "enrollment-peer.*"] {
        assert_eq!(used(&db, scope)?, 1, "{scope}");
    }
    assert_eq!(used(&db, "peer.*")?, 2);
    assert_eq!(
        relay.post(relay::CONFIRM_PATH, &confirm).await?.outcome,
        Outcome::Accepted
    );
    Ok(())
}

fn saturate(db: &Connection, scope: &str, limit: i64) -> rusqlite::Result<()> {
    db.execute("UPDATE limits SET used=1", [])?;
    let changed = db.execute(
        "UPDATE limits SET used=?2 WHERE scope GLOB ?1",
        rusqlite::params![scope, limit],
    )?;
    assert_eq!(changed, 1);
    Ok(())
}

fn used(db: &Connection, scope: &str) -> rusqlite::Result<i64> {
    db.query_row(
        "SELECT used FROM limits WHERE scope GLOB ?1",
        [scope],
        |row| row.get(0),
    )
}
