// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Hold earlier uploads to force the opposite completion order.

use super::{
    faults::{Connected, Reply, with_responses},
    wait_until,
};
use crate::{harness::TestResult, local_storage::input};
use axum::http::StatusCode;
use o_machine_roamie_core::{
    contract::{
        blob::MessageAttachment,
        identifiers::{LocalAttachmentId, LocalMessageId},
    },
    storage::{StagedAttachment, StorageError},
};

const FIRST: &str = "/v1/blobs?name=first";
const SECOND: &str = "/v1/blobs?name=second";

async fn enqueue(connected: &Connected, ordinal: u128, name: &str) -> TestResult<LocalMessageId> {
    enqueue_bytes(connected, ordinal, name, 16).await
}

async fn enqueue_bytes(
    connected: &Connected,
    ordinal: u128,
    name: &str,
    length: usize,
) -> TestResult<LocalMessageId> {
    let local = LocalMessageId::new(ordinal)?;
    let attachment_id = LocalAttachmentId::new(ordinal)?;
    let mut draft = input(local);
    draft
        .draft
        .attachments
        .push(MessageAttachment::Staged { attachment_id });
    connected
        .session
        .enqueue(
            draft,
            vec![StagedAttachment {
                local_message_id: local,
                attachment_id,
                mime: "application/octet-stream".into(),
                name: Some(name.into()),
                content: vec![42; length],
            }],
        )
        .await?;
    Ok(local)
}

async fn later_failure(first_reply: Reply) -> TestResult {
    with_responses(async move |connected| {
        let held = connected.hold_reply(FIRST, first_reply)?;
        connected.next_reply(SECOND, Reply::Reject(StatusCode::PAYLOAD_TOO_LARGE))?;
        let first = enqueue(&connected, 1, "first").await?;
        let second = enqueue(&connected, 2, "second").await?;
        let status = connected
            .runtime
            .subscribe()
            .wait_for(|s| s.upload_error.is_some())
            .await?;
        let failure = status.upload_error.ok_or("missing failure")?;
        assert_eq!(failure.id.message, second);
        assert_eq!(failure.error, StorageError::MediaTooLarge.into());
        held.arrived.await?;
        held.release
            .send(())
            .map_err(|()| "first upload cancelled")?;
        let result = wait_until(&connected.runtime, |s| {
            s.chat.messages.len() == 1 && s.chat.outbox.len() == 1
        })
        .await?;
        assert_eq!(result.chat.messages[0].local_message_id, Some(first));
        assert_eq!(connected.runtime.status().upload_error, Some(failure));
        connected.session.retry_uploads().await?;
        let done = wait_until(&connected.runtime, |s| {
            s.chat.outbox.is_empty() && s.chat.messages.len() == 2
        })
        .await?;
        assert_eq!(done.chat.messages[1].local_message_id, Some(second));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn later_refusal_preserves_an_in_flight_success() -> TestResult {
    later_failure(Reply::Forward).await
}

#[tokio::test]
async fn later_refusal_does_not_consume_the_first_attachments_retry() -> TestResult {
    later_failure(Reply::Reject(StatusCode::SERVICE_UNAVAILABLE)).await
}

#[tokio::test]
async fn retrying_one_part_preserves_its_siblings_failure_and_draft_order() -> TestResult {
    with_responses(async |connected| {
        let refused = Reply::Reject(StatusCode::PAYLOAD_TOO_LARGE);
        let held = connected.hold_reply(FIRST, refused)?;
        connected.next_reply(SECOND, Reply::Reject(StatusCode::FORBIDDEN))?;
        let local = LocalMessageId::new(4)?;
        let mut draft = input(local);
        let mut media = Vec::new();
        for (ordinal, name) in [(9, "first"), (2, "second")] {
            let attachment_id = LocalAttachmentId::new(ordinal)?;
            draft
                .draft
                .attachments
                .push(MessageAttachment::Staged { attachment_id });
            media.push(StagedAttachment {
                local_message_id: local,
                attachment_id,
                mime: "application/octet-stream".into(),
                name: Some(name.into()),
                content: vec![42; 16],
            });
        }
        connected.session.enqueue(draft, media).await?;
        held.arrived.await?;
        let mut changes = connected.runtime.subscribe();
        let initial = changes.wait_for(|s| s.upload_error.is_some()).await?;
        held.release
            .send(())
            .map_err(|()| "first upload cancelled")?;
        changes
            .wait_for(|s| s.upload_revision != initial.upload_revision)
            .await?;
        let errors = connected.session.upload_failures().await?;
        assert_eq!(errors.len(), 2);
        assert_eq!(errors[0].id.attachment, LocalAttachmentId::new(9)?);
        assert_eq!(Some(errors[1]), initial.upload_error);
        assert_eq!(connected.runtime.status().upload_error, Some(errors[0]));
        assert!(connected.session.retry_upload(errors[1].id).await?);
        assert!(!connected.session.retry_upload(errors[1].id).await?);
        wait_until(&connected.runtime, |s| {
            s.chat.outbox.first().is_some_and(|entry| {
                matches!(
                    entry.message.content.attachments.as_slice(),
                    [
                        MessageAttachment::Staged { .. },
                        MessageAttachment::Uploaded { .. }
                    ]
                )
            })
        })
        .await?;
        assert_eq!(connected.session.upload_failures().await?, [errors[0]]);
        connected.session.discard_unsent(local).await?;
        assert!(connected.session.upload_failures().await?.is_empty());
        assert_eq!(connected.runtime.status().upload_error, None);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn transient_retry_budget_is_bounded_and_manual_retry_rearms_it() -> TestResult {
    with_responses(async |connected| {
        connected.next_reply(FIRST, Reply::Reject(StatusCode::SERVICE_UNAVAILABLE))?;
        let retry = connected.hold_reply(FIRST, Reply::Reject(StatusCode::SERVICE_UNAVAILABLE))?;
        enqueue(&connected, 1, "first").await?;
        retry.arrived.await?;
        retry.release.send(()).map_err(|()| "retry cancelled")?;
        let failure = connected
            .runtime
            .subscribe()
            .wait_for(|s| s.upload_error.is_some())
            .await?
            .upload_error
            .ok_or("missing failure")?;
        // The test policy allows one retry with at most 20 ms of backoff.
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        assert_eq!(connected.session.upload_failures().await?, [failure]);
        connected.next_reply(FIRST, Reply::Reject(StatusCode::SERVICE_UNAVAILABLE))?;
        assert!(connected.session.retry_upload(failure.id).await?);
        wait_until(&connected.runtime, |s| {
            s.chat.outbox.is_empty() && s.chat.messages.len() == 1
        })
        .await?;
        assert!(connected.session.upload_failures().await?.is_empty());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn streamed_bytes_do_not_confirm_delivery_or_survive_a_discard() -> TestResult {
    with_responses(async |connected| {
        let held = connected.hold_reply(FIRST, Reply::Reject(StatusCode::FORBIDDEN))?;
        let first = enqueue(&connected, 1, "first").await?;
        held.arrived.await?;
        let progress = connected
            .runtime
            .subscribe()
            .wait_for(|status| {
                status
                    .upload_progress
                    .iter()
                    .any(|p| p.bytes_streamed == 16 && p.id.message == first)
            })
            .await?;
        let original = progress.upload_progress[0];
        assert_eq!(original.total_bytes, 16);
        assert!(connected.session.snapshot().await?.chat.messages.is_empty());
        connected.session.discard_unsent(first).await?;
        assert!(connected.runtime.status().upload_progress.is_empty());
        let retry = connected.hold_reply(FIRST, Reply::Forward)?;
        enqueue(&connected, 1, "first").await?;
        retry.arrived.await?;
        let _ = held.release.send(());
        let replacement = connected.runtime.status().upload_progress[0];
        assert_eq!(replacement.id, original.id);
        assert_ne!(replacement.attempt, original.attempt);
        retry
            .release
            .send(())
            .map_err(|()| "replacement cancelled")?;
        wait_until(&connected.runtime, |s| s.chat.messages.len() == 1).await?;
        assert!(connected.runtime.status().upload_progress.is_empty());
        assert!(connected.session.upload_failures().await?.is_empty());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn four_occupied_slots_keep_the_fifth_attachment_queued_until_capacity_returns() -> TestResult
{
    with_responses(async |connected| {
        let mut held = Vec::new();
        for number in 1..=4 {
            let name = format!("attachment-{number}");
            held.push(connected.hold_reply(&format!("/v1/blobs?name={name}"), Reply::Forward)?);
            enqueue(&connected, number, &name).await?;
        }
        let mut fifth = connected.hold_reply(FIRST, Reply::Forward)?;
        let last = enqueue(&connected, 5, "first").await?;
        for request in &mut held {
            (&mut request.arrived).await?;
        }
        let status = connected.runtime.status();
        assert_eq!(status.upload_progress.len(), 4);
        assert!(status.upload_progress.iter().all(|p| p.id.message != last));
        let completed = held.pop().ok_or("missing fourth part")?;
        completed
            .release
            .send(())
            .map_err(|()| "fourth cancelled")?;
        (&mut fifth.arrived).await?;
        let status = connected.runtime.status();
        assert_eq!(status.upload_progress.len(), 4);
        assert!(status.upload_progress.iter().any(|p| p.id.message == last));
        for request in held.into_iter().chain([fifth]) {
            request.release.send(()).map_err(|()| "upload cancelled")?;
        }
        let result = wait_until(&connected.runtime, |s| s.chat.messages.len() == 5).await?;
        let order = result
            .chat
            .messages
            .iter()
            .filter_map(|m| m.local_message_id.map(LocalMessageId::get))
            .collect::<Vec<_>>();
        assert_eq!(order, [1, 2, 3, 4, 5]);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn memory_pressure_defers_a_body_without_spending_its_retry_budget() -> TestResult {
    with_responses(async |connected| {
        // The fixture allows 64 bytes across four slots. A larger file runs alone.
        let earlier = connected.hold_reply(FIRST, Reply::Forward)?;
        let larger = connected.hold_reply(SECOND, Reply::Forward)?;
        let first = enqueue_bytes(&connected, 1, "first", 32).await?;
        earlier.arrived.await?;
        let second = enqueue_bytes(&connected, 2, "second", 65).await?;
        let progress = connected.runtime.status().upload_progress;
        assert_eq!(progress.len(), 1);
        assert_eq!(progress[0].id.message, first);
        assert!(connected.session.upload_failures().await?.is_empty());
        connected.session.discard_unsent(first).await?;
        let _ = earlier.release.send(());
        larger.arrived.await?;
        let progress = connected.runtime.status().upload_progress;
        assert_eq!(progress.len(), 1);
        assert_eq!(progress[0].id.message, second);
        assert_eq!(progress[0].total_bytes, 65);
        larger
            .release
            .send(())
            .map_err(|()| "large upload cancelled")?;
        let result = wait_until(&connected.runtime, |s| s.chat.messages.len() == 1).await?;
        assert_eq!(result.chat.messages[0].local_message_id, Some(second));
        Ok(())
    })
    .await
}
