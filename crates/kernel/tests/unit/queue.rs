// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `InterruptQueue` priority ordering, same-`SourceId` coalescing, cross-`SourceId` isolation, and shutdown wakeup.

use std::sync::Arc;

use kernel::engine::{Interrupt, InterruptKind, InterruptQueue, Priority};
use kernel::telemetry::RuntimeMetrics;
use kernel::worker::{Job, JobKind, JobOutcome};
use kernel::{CancelToken, KernelError};
use proto::event::{Event, EventKind, Part, Source};
use proto::{JobId, SourceId};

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

#[tokio::test]
async fn purged_inputs_record_cancelled_ids_and_same_source_completions_piggyback() -> TestResult {
    let q = InterruptQueue::with_capacity_and_metrics(2, Arc::new(RuntimeMetrics::new()));
    assert_eq!(q.max_depth(), 2);

    q.push(Interrupt {
        priority: Priority::Urgent,
        kind: InterruptKind::Input(sample_input(10, "cli:a", "discard me")?),
    });
    q.push(Interrupt {
        priority: Priority::Urgent,
        kind: InterruptKind::Cancel {
            source_id: SourceId::new("cli:a")?,
        },
    });
    assert!(q.is_empty());
    assert_eq!(q.cancelled_input_ids().as_ref(), &[10]);

    let job_a = Job {
        id: JobId::new("job_a")?,
        kind: JobKind::SubTask {
            goal: "compile".to_owned(),
            model: None,
            budget: None,
        },
        source: Some(Source::new(SourceId::new("cli:a")?, "cli")),
        target: None,
        summary: "compile".to_owned(),
    };
    let job_b = Job {
        id: JobId::new("job_b")?,
        kind: JobKind::SubTask {
            goal: "other".to_owned(),
            model: None,
            budget: None,
        },
        source: Some(Source::new(SourceId::new("feishu:b")?, "im")),
        target: None,
        summary: "other".to_owned(),
    };

    q.push(Interrupt {
        priority: Priority::Normal,
        kind: InterruptKind::JobFinished {
            job: job_a,
            outcome: JobOutcome::Completed {
                summary: "ok".to_owned(),
                artifacts: Vec::new(),
            },
        },
    });
    q.push(Interrupt {
        priority: Priority::Normal,
        kind: InterruptKind::JobFinished {
            job: job_b,
            outcome: JobOutcome::Completed {
                summary: "ok_b".to_owned(),
                artifacts: Vec::new(),
            },
        },
    });
    assert!(q.is_saturated());

    q.push(Interrupt {
        priority: Priority::Urgent,
        kind: InterruptKind::Input(sample_input(11, "cli:a", "is it done?")?),
    });

    let shutdown = CancelToken::new();
    let batch_a = q.pop_batch(&shutdown).await?;
    assert_eq!(batch_a.len(), 2);
    assert!(matches!(&batch_a[0].kind, InterruptKind::Input(ev) if ev.id == 11));
    assert!(
        matches!(&batch_a[1].kind, InterruptKind::JobFinished { job, .. } if job.id.as_str() == "job_a")
    );

    let batch_b = q.pop_batch(&shutdown).await?;
    assert_eq!(batch_b.len(), 1);
    assert!(
        matches!(&batch_b[0].kind, InterruptKind::JobFinished { job, .. } if job.id.as_str() == "job_b")
    );
    Ok(())
}
