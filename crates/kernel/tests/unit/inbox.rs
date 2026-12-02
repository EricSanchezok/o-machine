// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `PriorityInbox` four-tier priority ordering, saturation backpressure, `Urgent` bypass,
//! source purging, and cooperative `wait_and_drain` shutdown.

use kernel::runtime::{Envelope, PriorityInbox};
use kernel::{CancelToken, KernelError};
use proto::SourceId;
use proto::event::{Part, Priority, Source};

use crate::TestResult;

fn make_envelope(priority: Priority, sid: &str, text: &str) -> Result<Envelope, proto::IdError> {
    Ok(Envelope {
        source: Some(Source::new(SourceId::new(sid)?, "ch")),
        parts: vec![Part::text(text)],
        priority,
        channel_event_id: None,
        hop: 0,
    })
}

fn part_text(part: &Part) -> Option<&str> {
    match part {
        Part::Text { text } => Some(text.as_str()),
        Part::Blob { .. } | Part::Data { .. } => None,
    }
}

#[tokio::test]
async fn drains_strictly_by_priority_and_allows_urgent_when_saturated() -> TestResult {
    let inbox = PriorityInbox::new(3);
    assert!(inbox.is_empty());
    assert_eq!(inbox.max_depth(), 3);

    inbox.deliver(make_envelope(Priority::Low, "cron:daily", "low-1")?)?;
    inbox.deliver(make_envelope(Priority::Normal, "bot:b1", "norm-1")?)?;
    inbox.deliver(make_envelope(Priority::High, "cli:user", "high-1")?)?;
    assert!(inbox.is_saturated());

    // Non-Urgent deliveries reject with retryable backpressure once saturated.
    let overflow_err = inbox
        .deliver(make_envelope(Priority::High, "cli:user", "high-overflow")?)
        .err()
        .ok_or("expected saturation error")?;
    assert!(overflow_err.is_retryable());

    // Urgent barge-in always bypasses saturation backpressure.
    inbox.deliver(make_envelope(Priority::Urgent, "voice:mic", "urgent-1")?)?;
    assert_eq!(inbox.len(), 4);

    let drained = inbox.drain_ready();
    let texts: Vec<&str> = drained
        .iter()
        .filter_map(|e| part_text(e.parts.first()?))
        .collect();
    assert_eq!(texts, vec!["urgent-1", "high-1", "norm-1", "low-1"]);
    assert!(inbox.is_empty());
    Ok(())
}

#[tokio::test]
async fn purge_source_removes_matching_items_and_wait_and_drain_honors_shutdown() -> TestResult {
    let inbox = PriorityInbox::new(8);
    inbox.deliver(make_envelope(Priority::High, "tg:alice", "a1")?)?;
    inbox.deliver(make_envelope(Priority::Normal, "tg:bob", "b1")?)?;
    inbox.deliver(make_envelope(Priority::Urgent, "tg:alice", "a2")?)?;

    let removed = inbox.purge_source(&SourceId::new("tg:alice")?);
    assert_eq!(removed, 2);
    assert_eq!(inbox.len(), 1);

    let shutdown = CancelToken::new();
    let batch = inbox.wait_and_drain(&shutdown).await?;
    assert_eq!(batch.len(), 1);
    assert_eq!(part_text(&batch[0].parts[0]), Some("b1"));

    shutdown.cancel();
    assert_eq!(
        inbox.wait_and_drain(&shutdown).await,
        Err(KernelError::ShuttingDown)
    );
    Ok(())
}
