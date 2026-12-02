// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `InterruptQueue` priority ordering, same-`SourceId` coalescing, cross-`SourceId` isolation, and shutdown wakeup.

use kernel::engine::{Interrupt, InterruptKind, InterruptQueue, Priority};
use kernel::{CancelToken, KernelError};
use proto::SourceId;
use proto::event::{Event, EventKind, Part, Source};

use crate::TestResult;

fn sample_input(id: u64, src_id: &str, text: &str) -> Result<Event, proto::IdError> {
    let sid = SourceId::new(src_id)?;
    Ok(Event {
        id,
        job_id: None,
        source: Some(Source::new(sid, "cli")),
        kind: EventKind::User {
            parts: vec![Part::text(text)],
        },
        interrupted: false,
        created_at: 0,
    })
}

#[tokio::test]
async fn coalesces_same_source_orders_priorities_and_wakes_on_shutdown() -> TestResult {
    let q = InterruptQueue::new();
    assert!(q.is_empty());
    let shutdown = CancelToken::new();

    q.push(Interrupt {
        priority: Priority::Low,
        kind: InterruptKind::Input(sample_input(1, "cron:daily", "digest")?),
    });
    q.push(Interrupt {
        priority: Priority::Urgent,
        kind: InterruptKind::Input(sample_input(2, "cli:a", "hello")?),
    });
    q.push(Interrupt {
        priority: Priority::Urgent,
        kind: InterruptKind::Input(sample_input(3, "cli:a", "world")?),
    });
    q.push(Interrupt {
        priority: Priority::Urgent,
        kind: InterruptKind::Input(sample_input(4, "feishu:b", "other")?),
    });
    assert_eq!(q.len(), 4);

    let batch_1 = q.pop_batch(&shutdown).await?;
    assert_eq!(batch_1.len(), 2);

    let batch_2 = q.pop_batch(&shutdown).await?;
    assert_eq!(batch_2.len(), 1);
    assert_eq!(
        batch_2[0].source_id().map(SourceId::as_str),
        Some("feishu:b")
    );

    let batch_3 = q.pop_batch(&shutdown).await?;
    assert_eq!(batch_3.len(), 1);
    assert_eq!(
        batch_3[0].source_id().map(SourceId::as_str),
        Some("cron:daily")
    );
    assert!(q.is_empty());

    shutdown.cancel();
    assert_eq!(q.pop_batch(&shutdown).await, Err(KernelError::ShuttingDown));
    Ok(())
}
