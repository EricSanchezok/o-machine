// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Actual `BotPool` execution over a paired SDK client. No external model is called.

use super::{enroll, faults::with_responses, host, open, operator, wait_until};
use crate::{
    bots_and_voice::{OrdinaryReply, test_usage},
    harness::{DeviceVault, TestResult, run_gateway, with_gateway},
    local_storage::{database_path, layout},
};
use async_trait::async_trait;
use kernel::{
    CancelToken,
    oracle::{FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle},
    store::BlobStore,
};
use o_machine_roamie_core::{
    RoamieError,
    contract::{
        blob::MessageAttachment,
        bot::{BotMessageOrigin, BotRow},
        chat::{ChatPart, MessageDraft},
        connection::ConnectionState,
        identifiers::LocalMessageId,
    },
    runtime::{BotInstructionReceipt, BotThread, BotThreadSnapshot, MediaUpload, RuntimeError},
};
use proto::{
    BotId, Priority,
    event::{AssistantTurn, EventKind, Part},
    store::{BotQuery, BotStatus},
};
use sdk::CreatePairingRequest;
use std::sync::Arc;

pub(super) async fn until(
    thread: &mut BotThread,
    condition: impl Fn(&BotThreadSnapshot) -> bool,
) -> TestResult<BotThreadSnapshot> {
    let mut view = thread.snapshot().await?;
    loop {
        if condition(&view) {
            return Ok(view);
        }
        if view.connection == ConnectionState::Disconnected {
            return Err(format!("Bot subscription failed: {view:?}").into());
        }
        view = thread.changed().await?;
    }
}

pub(super) async fn ready(thread: &mut BotThread) -> TestResult<BotThreadSnapshot> {
    until(thread, |view| view.connection == ConnectionState::Connected).await
}

#[tokio::test]
async fn data_only_pairing_cannot_create_a_bot_draft_by_submitting_a_revision() -> TestResult {
    with_gateway(|client, id| async move {
        let root = tempfile::tempdir()?;
        let runtime = open(
            &layout(root.path())?,
            Arc::new(DeviceVault::default()),
            host(),
        )
        .await?;
        let pairing = enroll(
            &runtime,
            &operator(&client, &id)?,
            CreatePairingRequest::data_only(None),
        )
        .await?;
        let session = runtime.activate(&pairing).await?;
        wait_until(&runtime, |_| true).await?;
        let bot = BotId::new("bot_elsewhere")?;
        let result = session
            .send_bot_composition(&bot, LocalMessageId::new(1)?, Vec::new())
            .await;
        let db = rusqlite::Connection::open(database_path(root.path()))?;
        let count: i64 = db.query_row(
            "SELECT count(*) FROM compositions WHERE recipient <> ''",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(count, 0);
        assert_eq!(result, Err(RuntimeError::PermissionDenied));
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn directory_and_mutations_remain_bound_to_the_selected_bot() -> TestResult {
    with_responses(async |connected| {
        let session = connected.session;
        let first = session.spawn_bot("first".into(), "organize".into()).await?;
        let second = session.spawn_bot("second".into(), "build".into()).await?;
        let directory = session
            .query_bots(BotQuery {
                limit: 1,
                ..BotQuery::default()
            })
            .await?;
        assert_eq!(directory.items.len(), 1);
        let rest = session
            .query_bots(BotQuery {
                limit: 1,
                cursor: directory.next_cursor,
                ..BotQuery::default()
            })
            .await?;
        assert_eq!(rest.items.len(), 1);
        assert_ne!(directory.items[0].bot_id, rest.items[0].bot_id);
        assert!(rest.next_cursor.is_none());
        let mut original = session.open_bot(first.bot_id.clone()).await?;
        ready(&mut original).await?;
        let draft = MessageDraft {
            text: "hello".into(),
            ..MessageDraft::default()
        };
        let instruction = original.prepare_instruction(&draft, Priority::High)?;
        assert!(matches!(
            original.prepare_instruction(&MessageDraft::default(), Priority::High),
            Err(RuntimeError::Domain(RoamieError::EmptyMessage))
        ));
        let mut current = session.open_bot(second.bot_id.clone()).await?;
        ready(&mut current).await?;
        let stale = RuntimeError::from(RoamieError::StaleOperation);
        assert_eq!(original.stop().await, Err(stale));
        assert_eq!(current.send_instruction(&instruction).await, Err(stale));
        assert!(!current.stop().await?);
        assert_eq!(current.rename("builder".into()).await?.name, "builder");
        let renamed = until(&mut current, |view| {
            view.activity
                .as_ref()
                .is_some_and(|bot| bot.name == "builder")
        })
        .await?;
        assert_eq!(renamed.activity.ok_or("missing Bot")?.bot_id, second.bot_id);
        assert_eq!(current.close_permanently().await?.status, BotStatus::Closed);
        until(&mut current, |view| {
            view.activity
                .as_ref()
                .is_some_and(|bot| bot.status.is_closed())
        })
        .await?;
        let mut reopened = session.open_bot(first.bot_id.clone()).await?;
        ready(&mut reopened).await?;
        assert_eq!(original.close_permanently().await, Err(stale));
        assert_eq!(original.snapshot().await.err(), Some(stale));
        assert_eq!(
            session
                .query_bots(BotQuery {
                    status: Some(BotStatus::Closed),
                    limit: 10,
                    ..BotQuery::default()
                })
                .await?
                .items
                .len(),
            1
        );
        assert!(matches!(
            session
                .open_bot(BotId::new(format!("bot:{}", first.bot_id))?)
                .await,
            Err(RuntimeError::Domain(RoamieError::InvalidIdentifier))
        ));
        let data = enroll(
            &connected.runtime,
            &connected.admin,
            CreatePairingRequest::data_only(None),
        )
        .await?;
        let restricted = connected.runtime.activate(&data).await?;
        wait_until(&connected.runtime, |_| true).await?;
        assert_eq!(reopened.stop().await, Err(stale));
        assert_eq!(
            restricted.open_bot(first.bot_id).await.err(),
            Some(RuntimeError::PermissionDenied)
        );
        assert_eq!(
            restricted.bot_activity().await,
            Err(RuntimeError::PermissionDenied)
        );
        Ok(())
    })
    .await
}

struct PausedBot;

#[async_trait]
impl Oracle for PausedBot {
    fn model(&self, name: &str) -> Option<ModelSpec> {
        OrdinaryReply.model(name)
    }
    fn models(&self) -> Vec<ModelSpec> {
        OrdinaryReply.models()
    }

    async fn infer(
        &self,
        request: InferRequest<'_>,
        _: &dyn BlobStore,
        cancel: &CancelToken,
        emit: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        let finish = request.context.items.iter().any(|step| {
            let EventKind::User { parts } = step else {
                return false;
            };
            parts
                .iter()
                .any(|part| matches!(part, Part::Text { text } if text.ends_with("finish now")))
        });
        let mut turn = AssistantTurn::default();
        let finish_reason = if finish {
            turn.parts.push(Part::text("completed"));
            FinishReason::Stop
        } else {
            emit(InferDelta::Reasoning("hidden reasoning"));
            for token in ["visible", " ", "preview"] {
                emit(InferDelta::Text(token));
            }
            cancel.cancelled().await;
            FinishReason::Cancelled
        };
        Ok(InferOutcome {
            turn,
            finish_reason,
            usage: test_usage(request.model),
        })
    }
}

async fn start_work(thread: &mut BotThread) -> TestResult {
    let blob = thread
        .upload_attachment(MediaUpload::new(
            "text/plain".into(),
            Some("work.txt".into()),
            b"task data".to_vec(),
        ))
        .await?;
    let draft = MessageDraft {
        text: "  start".into(),
        attachments: vec![MessageAttachment::Uploaded { blob }],
    };
    let instruction = thread.prepare_instruction(&draft, Priority::High)?;
    assert_eq!(
        thread.send_instruction(&instruction).await?,
        BotInstructionReceipt::Enqueued
    );
    assert_eq!(
        thread.send_instruction(&instruction).await?,
        BotInstructionReceipt::AlreadyAccepted
    );
    let state = until(thread, |view| {
        view.timeline
            .as_ref()
            .and_then(o_machine_roamie_core::BotTimeline::preview)
            .is_some_and(|p| p.text == "visible preview")
    })
    .await?;
    let timeline = state.timeline.ok_or("missing history")?;
    assert!(matches!(&timeline.rows()[..], [
        BotRow::Message {
            origin: BotMessageOrigin::ThisDevice,
            parts: [ChatPart::Text { text }, ChatPart::Blob { .. }], ..
        },
        BotRow::Process(_),
    ] if text == "  start"));
    assert!(!format!("{timeline:?}").contains("preview"));
    Ok(())
}

fn finished(view: &BotThreadSnapshot) -> bool {
    let Some(timeline) = view.timeline.as_ref() else {
        return false;
    };
    view.activity
        .as_ref()
        .is_some_and(|bot| bot.status == BotStatus::Idle)
        && timeline.preview().is_none()
        && matches!(
            timeline.rows().last(),
            Some(BotRow::Message { parts: [ChatPart::Text { text }], .. }) if text == "completed"
        )
}

fn finish_draft() -> MessageDraft {
    MessageDraft {
        text: "finish now".into(),
        ..MessageDraft::default()
    }
}

#[tokio::test]
async fn stop_wake_and_replay_share_no_history_with_the_channel() -> TestResult {
    run_gateway(Some(Arc::new(PausedBot)), |client, id| async move {
        let root = tempfile::tempdir()?;
        let runtime = open(&layout(root.path())?, Arc::default(), host()).await?;
        let admin = operator(&client, &id)?;
        let pairing = enroll(&runtime, &admin, CreatePairingRequest::full(None)).await?;
        let session = runtime.activate(&pairing).await?;
        wait_until(&runtime, |_| true).await?;
        let bot = session
            .spawn_bot("assistant".into(), "review".into())
            .await?;
        let mut thread = session.open_bot(bot.bot_id.clone()).await?;
        ready(&mut thread).await?;
        start_work(&mut thread).await?;
        session.pin_progress(Some(bot.bot_id.clone()), None).await?;
        let pin = runtime.status().progress.ok_or("no local pin")?;
        assert!(pin.running);
        runtime.unpin_progress(pin.reference).await?;
        assert!(runtime.status().progress.is_none());
        // Local unpin did not cancel the remote turn. Only this command should.
        assert!(thread.stop().await?);
        until(&mut thread, |view| {
            view.activity
                .as_ref()
                .is_some_and(|bot| bot.status == BotStatus::Cancelled)
                && view
                    .timeline
                    .as_ref()
                    .is_some_and(|timeline| timeline.preview().is_none())
        })
        .await?;
        let instruction = thread.prepare_instruction(&finish_draft(), Priority::High)?;
        thread.send_instruction(&instruction).await?;
        until(&mut thread, finished).await?;

        let cloud = admin
            .timeline()
            .events_before(&format!("bot:{}", bot.bot_id), None, Some(100))
            .await?;
        let inputs = cloud
            .events
            .iter()
            .filter(|event| matches!(event.kind, EventKind::User { .. }))
            .count();
        assert_eq!(inputs, 2);
        assert!(session.snapshot().await?.chat.messages.is_empty());

        let next = runtime.activate(&pairing).await?;
        wait_until(&runtime, |_| true).await?;
        assert!(thread.snapshot().await.is_err());
        let mut restored = next.open_bot(bot.bot_id).await?;
        let mut timeline = ready(&mut restored)
            .await?
            .timeline
            .ok_or("missing replay")?;
        while restored.load_earlier(&mut timeline, 1).await? {}
        assert!(matches!(
            timeline.rows().first(),
            Some(BotRow::Message {
                origin: BotMessageOrigin::ThisDevice,
                ..
            })
        ));
        assert_eq!(
            restored.send_instruction(&instruction).await?,
            BotInstructionReceipt::AlreadyAccepted
        );
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn urgent_follow_up_interrupts_a_step_without_stopping_the_bot() -> TestResult {
    run_gateway(Some(Arc::new(PausedBot)), |client, id| async move {
        let root = tempfile::tempdir()?;
        let runtime = open(&layout(root.path())?, Arc::default(), host()).await?;
        let admin = operator(&client, &id)?;
        let pairing = enroll(&runtime, &admin, CreatePairingRequest::full(None)).await?;
        let session = runtime.activate(&pairing).await?;
        wait_until(&runtime, |_| true).await?;
        let bot = session
            .spawn_bot("assistant".into(), "review".into())
            .await?;
        let mut observer = session.open_bot(bot.bot_id).await?;
        ready(&mut observer).await?;
        start_work(&mut observer).await?;
        let composer = observer.clone();
        let follow_up = composer.prepare_instruction(&finish_draft(), Priority::Urgent)?;
        let (result, receipt) = tokio::join!(
            until(&mut observer, finished),
            composer.send_instruction(&follow_up)
        );
        assert_eq!(receipt?, BotInstructionReceipt::Enqueued);
        drop(composer);
        let first_result = result?.timeline.ok_or("missing result")?;
        let first_response = first_result.rows().last().and_then(|row| match row {
            BotRow::Message { event_id, .. } => Some(*event_id),
            BotRow::Process(_) => None,
        }).ok_or("missing first response")?;

        // A new user action with the same text must run again. This also pushes
        // the first input outside the live three-event window.
        let repeat = observer.prepare_instruction(&finish_draft(), Priority::Urgent)?;
        assert_eq!(observer.send_instruction(&repeat).await?, BotInstructionReceipt::Enqueued);
        let repeated = until(&mut observer, |view| {
            finished(view) && view.timeline.as_ref().is_some_and(|timeline| {
                matches!(timeline.rows().last(), Some(BotRow::Message { event_id, .. }) if *event_id > first_response)
            })
        }).await?;
        let mut history = repeated.timeline.ok_or("missing repeated result")?;
        assert!(observer.load_earlier(&mut history, 1).await?);
        while observer.load_earlier(&mut history, 1).await? {}
        let inputs = history.rows().iter().filter(|row| matches!(row,
            BotRow::Message { origin: BotMessageOrigin::ThisDevice, .. }
        )).count();
        assert_eq!(inputs, 3);
        assert!(matches!(
            history.rows().first(),
            Some(BotRow::Message {
                origin: BotMessageOrigin::ThisDevice,
                ..
            })
        ));
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}
