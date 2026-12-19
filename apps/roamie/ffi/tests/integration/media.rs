// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{
    harness::{TestResult, with_gateway},
    host::{Device, connected, enroll},
};
use o_machine_roamie_ffi::{
    FailureCode, MediaCancellation,
    callbacks::{MediaIoFailure, MediaReader, MediaWriter},
    types::{
        BlobDisposition, ChatPart, MessageAttachment, MessageDraft, NetworkState, Priority,
        RowContent, SendMessageInput, StagedAttachment,
    },
};
use std::sync::{Arc, Mutex};

struct Reader(Mutex<Vec<u8>>);
impl MediaReader for Reader {
    fn read(&self, max_bytes: u32) -> Result<Vec<u8>, MediaIoFailure> {
        let mut content = self.0.lock().map_err(|_| MediaIoFailure::Unavailable)?;
        let count = content.len().min(max_bytes as usize);
        Ok(content.drain(..count).collect())
    }
}

struct Writer(Arc<Mutex<Vec<u8>>>);
impl MediaWriter for Writer {
    fn write(&self, offset: u64, total_bytes: u64, bytes: Vec<u8>) -> Result<(), MediaIoFailure> {
        let mut data = self.0.lock().map_err(|_| MediaIoFailure::Unavailable)?;
        if offset != data.len() as u64 || offset + bytes.len() as u64 > total_bytes {
            return Err(MediaIoFailure::Unavailable);
        }
        data.extend(bytes);
        Ok(())
    }
}

#[tokio::test]
async fn readers_writers_and_renderer_lifetimes_span_only_one_visible_transfer() -> TestResult {
    with_gateway(|client, id| async move {
        let device = Device::new()?;
        let (runtime, _) = device.open(NetworkState::Online).await?;
        let pairing = enroll(&runtime, &client, &id).await?;
        let session = connected(&runtime, pairing).await?;
        let bot = session.spawn_bot("media".into(), "listen".into()).await?;
        let thread = session.open_bot(bot.bot_id).await?;
        let data = vec![12; 655_371];
        let upload = |length, token| {
            thread.upload_attachment(
                "audio/test".into(),
                None,
                length,
                Box::new(Reader(Mutex::new(data.clone()))),
                token,
            )
        };
        let cancelled = MediaCancellation::new();
        cancelled.cancel();
        assert_eq!(
            upload(1, cancelled)
                .await
                .err()
                .ok_or("cancelled upload")?
                .failure()
                .code,
            FailureCode::OperationCancelled
        );
        assert_eq!(
            upload(10, MediaCancellation::new())
                .await
                .err()
                .ok_or("growing source")?
                .failure()
                .code,
            FailureCode::InvalidAttachment
        );
        let blob = upload(data.len() as u64, MediaCancellation::new()).await?;
        let output = Arc::new(Mutex::new(Vec::new()));
        session
            .stream_media(
                blob.blob_id.clone(),
                Box::new(Writer(output.clone())),
                MediaCancellation::new(),
            )
            .await?;
        assert_eq!(*output.lock().map_err(|_| "writer failed")?, data);
        assert_eq!(
            session
                .media(blob.blob_id.clone(), MediaCancellation::new())
                .await?,
            data
        );
        let link = session
            .media_link(blob.blob_id, BlobDisposition::Inline, None)
            .await?;
        assert!(link.current_url().await?.contains("?ticket="));
        assert!(link.expires_at_ms().await? > 0);
        let token = MediaCancellation::new();
        let cancel = token.clone();
        let (renewal, ()) = tokio::join!(link.renewed_url(token), async {
            tokio::task::yield_now().await;
            cancel.cancel();
        });
        assert_eq!(
            renewal.err().ok_or("renewal survived")?.failure().code,
            FailureCode::OperationCancelled
        );
        assert!(link.refresh().await?.contains("?ticket="));
        link.cancel();
        assert_eq!(
            link.current_url()
                .await
                .err()
                .ok_or("link remained active")?
                .failure()
                .code,
            FailureCode::OperationCancelled
        );
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn one_committed_channel_row_replaces_its_staged_echo_after_upload() -> TestResult {
    with_gateway(|client, id| async move {
        let device = Device::new()?;
        let (runtime, _) = device.open(NetworkState::Online).await?;
        let pairing = enroll(&runtime, &client, &id).await?;
        let session = connected(&runtime, pairing).await?;
        session.discover_services().await?;
        session.model_choices().await?;
        session.context_occupancy().await?;
        let changes = runtime.subscribe();
        let attachment_id = u128::MAX.to_string();
        let draft = MessageDraft {
            text: "media".into(),
            attachments: vec![MessageAttachment::Staged {
                attachment_id: attachment_id.clone(),
            }],
        };
        let input = SendMessageInput {
            priority: Priority::High,
            local_message_id: "1".into(),
            draft,
            reply_to: None,
        };
        let part = StagedAttachment {
            local_message_id: "1".into(),
            attachment_id,
            mime: "text/plain".into(),
            name: Some("x.txt".into()),
            content: b"payload".to_vec(),
        };
        session.enqueue(input, vec![part]).await?;
        loop {
            changes.latest().await?;
            let chat = session.snapshot().await?.chat;
            if chat.outbox.is_empty() && !chat.messages.is_empty() {
                assert_eq!(chat.messages.len(), 1);
                assert_eq!(chat.rows.len(), 1);
                assert!(matches!(chat.rows[0].content, RowContent::Channel { .. }));
                assert_eq!(chat.messages[0].local_message_id.as_deref(), Some("1"));
                assert!(matches!(
                    chat.messages[0].parts.last(),
                    Some(ChatPart::Blob { .. })
                ));
                break;
            }
            changes.changed().await?;
        }
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}

struct PausedReader {
    entered: Arc<tokio::sync::Notify>,
    resume: Mutex<std::sync::mpsc::Receiver<()>>,
    reads: std::sync::atomic::AtomicUsize,
    finished: std::sync::mpsc::Sender<usize>,
}

impl MediaReader for PausedReader {
    fn read(&self, _: u32) -> Result<Vec<u8>, MediaIoFailure> {
        if self
            .reads
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            == 0
        {
            self.entered.notify_one();
            self.resume
                .lock()
                .map_err(|_| MediaIoFailure::Unavailable)?
                .recv_timeout(std::time::Duration::from_secs(3))
                .map_err(|_| MediaIoFailure::Unavailable)?;
        }
        Ok(vec![1])
    }
}

impl Drop for PausedReader {
    fn drop(&mut self) {
        let _ = self.finished.send(*self.reads.get_mut());
    }
}

#[tokio::test]
async fn changing_focus_during_a_blocking_read_never_requests_another_native_chunk() -> TestResult {
    with_gateway(|client, id| async move {
        let device = Device::new()?;
        let (runtime, _) = device.open(NetworkState::Online).await?;
        let pairing = enroll(&runtime, &client, &id).await?;
        let session = connected(&runtime, pairing).await?;
        let bot = session.spawn_bot("files".into(), "review".into()).await?;
        let first = session.open_bot(bot.bot_id.clone()).await?;
        let (resume, paused) = std::sync::mpsc::channel();
        let (finished, count) = std::sync::mpsc::channel();
        let entered = Arc::new(tokio::sync::Notify::new());
        let reader = PausedReader {
            entered: entered.clone(),
            resume: Mutex::new(paused),
            reads: 0.into(),
            finished,
        };
        let uploading = tokio::spawn(async move {
            first
                .upload_attachment(
                    "text/plain".into(),
                    None,
                    4,
                    Box::new(reader),
                    MediaCancellation::new(),
                )
                .await
        });
        entered.notified().await;
        let _next = session.open_bot(bot.bot_id).await?;
        let result = uploading.await?;
        resume.send(())?;
        assert_eq!(
            result.err().ok_or("stale upload")?.failure().code,
            FailureCode::StaleOperation
        );
        let calls = tokio::task::spawn_blocking(move || {
            count.recv_timeout(std::time::Duration::from_secs(3))
        })
        .await??;
        assert_eq!(calls, 1);
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}
