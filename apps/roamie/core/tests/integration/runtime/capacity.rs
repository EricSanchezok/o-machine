// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Hold real HTTP requests open so a successful operation proves independent capacity.

use super::{
    bots::ready,
    faults::{Connected, Reply, with_responses},
    wait_until,
};
use crate::harness::TestResult;
use axum::http::StatusCode;
use gateway::protocol::{PATH_BLOBS, PATH_CONTROL};
use o_machine_roamie_core::{
    RoamieError,
    contract::identifiers::LocalMessageId,
    runtime::{BotThread, MediaUpload, RuntimeError},
};
use proto::control::BlobDisposition;
use std::time::Duration;

async fn focused_bot(connected: &Connected) -> TestResult<BotThread> {
    let mut thread = connected
        .session
        .open_bot(connected.spawn_bot().await?)
        .await?;
    ready(&mut thread).await?;
    Ok(thread)
}

#[tokio::test]
async fn downloads_and_location_leave_room_for_queries_and_cancellation() -> TestResult {
    with_responses(async |connected| {
        let thread = focused_bot(&connected).await?;
        let watch = super::location::hold_watch(&connected).await?;
        let mut downloads = Vec::new();
        for number in 0..4 {
            let id = connected.upload_blob(vec![number]).await?;
            let path = format!("{PATH_BLOBS}/{id}");
            let held = connected.hold_reply(&path, Reply::Forward)?;
            let handle = connected.session.clone();
            let task = tokio::spawn(async move { handle.media(id).await });
            held.arrived.await?;
            downloads.push((held.release, task));
        }
        let session = &connected.session;
        let extra = connected.upload_blob(vec![42]).await?;
        assert_eq!(
            session.media(extra.clone()).await,
            Err(RuntimeError::AtCapacity)
        );
        assert!(!thread.stop().await?);
        session
            .media_link(extra, BlobDisposition::Inline, None)
            .await?;
        let mut queries = Vec::new();
        for _ in 0..4 {
            let held = connected.hold_reply(PATH_CONTROL, Reply::Forward)?;
            let handle = session.clone();
            let task = tokio::spawn(async move { handle.model_choices().await });
            held.arrived.await?;
            queries.push((held.release, task));
        }
        assert!(matches!(
            session.model_choices().await,
            Err(RuntimeError::AtCapacity)
        ));
        assert!(!thread.stop().await?);
        for (release, task) in queries {
            release.send(()).map_err(|()| "query interrupted")?;
            task.await??;
        }
        for (release, task) in downloads {
            release.send(()).map_err(|()| "download interrupted")?;
            task.await??;
        }
        watch.send(()).map_err(|()| "location watch interrupted")?;
        Ok(())
    })
    .await
}

fn direct_upload(size: usize) -> MediaUpload {
    MediaUpload::new("text/plain".into(), Some("direct".into()), vec![42; size])
}

#[tokio::test]
async fn bot_and_staged_uploads_share_bytes_and_cancellation_releases_capacity() -> TestResult {
    with_responses(async |connected| {
        let thread = focused_bot(&connected).await?;
        let owner = thread.clone();
        let held = connected.hold_reply("/v1/blobs?name=direct", Reply::Forward)?;
        let direct = tokio::spawn(async move { owner.upload_attachment(direct_upload(48)).await });
        held.arrived.await?;
        assert_eq!(
            thread.upload_attachment(direct_upload(17)).await,
            Err(RuntimeError::AtCapacity)
        );
        thread.upload_attachment(direct_upload(16)).await?;
        assert!(!thread.stop().await?);
        let waiting = connected.hold_reply("/v1/blobs?name=queued", Reply::Forward)?;
        connected.enqueue_attachment(1, "queued", 48).await?;
        assert!(connected.runtime.status().upload_progress.is_empty());
        direct.abort();
        assert!(direct.await.is_err_and(|error| error.is_cancelled()));
        waiting.arrived.await?;
        let _ = held.release.send(());
        assert_eq!(
            thread.upload_attachment(direct_upload(17)).await,
            Err(RuntimeError::AtCapacity)
        );
        waiting
            .release
            .send(())
            .map_err(|()| "staged part cancelled")?;
        wait_until(&connected.runtime, |snapshot| {
            snapshot.chat.messages.len() == 1
        })
        .await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn deferred_media_is_read_only_after_admission_and_must_match_the_declared_size() -> TestResult
{
    with_responses(async |connected| {
        let thread = focused_bot(&connected).await?;
        let from_file =
            |size| MediaUpload::from_reader("text/plain".into(), None, size, &b"abc"[..]);
        for size in [0, 2, 4] {
            assert_eq!(
                thread.upload_attachment(from_file(size)).await,
                Err(RoamieError::InvalidAttachment.into())
            );
        }
        let invalid = MediaUpload::new("image/*".into(), None, vec![1]);
        assert_eq!(
            thread.upload_attachment(invalid).await,
            Err(RoamieError::InvalidAttachment.into())
        );
        let receipt = thread.upload_attachment(from_file(3)).await?;
        assert_eq!(connected.session.media(receipt.blob_id).await?, b"abc");

        let mut held = Vec::new();
        for _ in 0..4 {
            let barrier = connected.hold_reply("/v1/blobs?name=direct", Reply::Forward)?;
            let owner = thread.clone();
            let task = tokio::spawn(async move { owner.upload_attachment(direct_upload(1)).await });
            barrier.arrived.await?;
            held.push((barrier.release, task));
        }
        // A mismatched length would fail if read before the slot check.
        assert_eq!(
            thread.upload_attachment(from_file(2)).await,
            Err(RuntimeError::AtCapacity)
        );
        assert!(!thread.stop().await?);
        connected.session.model_choices().await?;
        for (release, task) in held {
            release.send(()).map_err(|()| "direct upload interrupted")?;
            task.await??;
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn retiring_a_bot_cannot_reuse_bytes_still_owned_by_a_blocking_reader() -> TestResult {
    use tokio::sync::oneshot;
    struct HeldFile(Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>);

    impl std::io::Read for HeldFile {
        fn read(&mut self, target: &mut [u8]) -> std::io::Result<usize> {
            let Some((started, release)) = self.0.take() else {
                return Ok(0);
            };
            let _ = started.send(());
            release.blocking_recv().map_err(std::io::Error::other)?;
            target.fill(1);
            Ok(target.len())
        }
    }

    with_responses(async |connected| {
        let thread = focused_bot(&connected).await?;
        let bot = thread.bot_id().clone();
        let (started, reading) = oneshot::channel();
        let (release, held) = oneshot::channel();
        let file = HeldFile(Some((started, held)));
        let media = MediaUpload::from_reader("text/plain".into(), None, 64, file);
        let upload = tokio::spawn(async move { thread.upload_attachment(media).await });
        reading.await?;
        let replacement = connected.session.open_bot(bot).await?;
        assert_eq!(upload.await?, Err(RoamieError::StaleOperation.into()));
        assert_eq!(
            replacement.upload_attachment(direct_upload(1)).await,
            Err(RuntimeError::AtCapacity)
        );
        connected.enqueue_attachment(1, "queued", 16).await?;
        assert!(connected.runtime.status().upload_progress.is_empty());
        release.send(()).map_err(|()| "reader exited early")?;
        wait_until(&connected.runtime, |s| s.chat.messages.len() == 1).await?;
        replacement.upload_attachment(direct_upload(64)).await?;
        Ok(())
    })
    .await
}

enum Retry {
    Automatic,
    One,
    All,
}

async fn retry_before_deferred_part(retry: Retry) -> TestResult {
    with_responses(async move |connected| {
        let path = "/v1/blobs?name=first";
        let status = match retry {
            Retry::Automatic => StatusCode::SERVICE_UNAVAILABLE,
            Retry::One | Retry::All => StatusCode::FORBIDDEN,
        };
        let failure = connected.hold_reply(path, Reply::Reject(status))?;
        let next_attempt = connected.hold_reply(path, Reply::Forward)?;
        let running = connected.hold_reply("/v1/blobs?name=running", Reply::Forward)?;
        let later = connected.hold_reply("/v1/blobs?name=later", Reply::Forward)?;
        let first = connected.enqueue_attachment(1, "first", 8).await?;
        failure.arrived.await?;
        let initial_progress = connected
            .wait_for_upload_progress(|upload| upload.id.message == first)
            .await?;
        assert_eq!(initial_progress.len(), 1);
        let initial = initial_progress[0];
        let running_id = connected.enqueue_attachment(2, "running", 48).await?;
        running.arrived.await?;
        connected.enqueue_attachment(3, "later", 48).await?;
        failure
            .release
            .send(())
            .map_err(|()| "first attempt cancelled")?;

        // After the first failure, 16 bytes are free. The later 48-byte part
        // cannot start, but must not hide the retry of the earlier 8-byte part.
        if !matches!(retry, Retry::Automatic) {
            let failed = connected
                .runtime
                .subscribe()
                .wait_for(|s| s.upload_error.is_some())
                .await?
                .upload_error
                .ok_or("missing failure")?;
            match retry {
                Retry::One => assert!(connected.session.retry_upload(failed.id).await?),
                Retry::All => connected.session.retry_uploads().await?,
                Retry::Automatic => unreachable!(),
            }
        }
        tokio::time::timeout(Duration::from_secs(2), next_attempt.arrived).await??;
        let progress = connected
            .wait_for_upload_progress(|upload| {
                upload.id == initial.id && upload.attempt != initial.attempt
            })
            .await?;
        assert_eq!(progress.len(), 2);
        assert!(
            progress
                .iter()
                .any(|upload| upload.id.message == running_id)
        );
        next_attempt
            .release
            .send(())
            .map_err(|()| "retry cancelled")?;
        running
            .release
            .send(())
            .map_err(|()| "running upload cancelled")?;
        later.arrived.await?;
        later
            .release
            .send(())
            .map_err(|()| "later upload cancelled")?;
        let snapshot = wait_until(&connected.runtime, |s| s.chat.messages.len() == 3).await?;
        let order = snapshot
            .chat
            .messages
            .iter()
            .filter_map(|message| message.local_message_id.map(LocalMessageId::get))
            .collect::<Vec<_>>();
        assert_eq!(order, [1, 2, 3]);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn timed_retry_can_run_before_a_later_memory_waiter() -> TestResult {
    retry_before_deferred_part(Retry::Automatic).await
}

#[tokio::test]
async fn explicit_retries_can_run_before_a_later_memory_waiter() -> TestResult {
    retry_before_deferred_part(Retry::One).await?;
    retry_before_deferred_part(Retry::All).await
}
