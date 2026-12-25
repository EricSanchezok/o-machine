// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{
    harness::{TestResult, with_gateway},
    host::{Device, assert_failure, connected, enroll, host, pending_read},
};
use o_machine_roamie_ffi::{
    FailureCode, MediaCancellation, MediaLink,
    callbacks::{MediaIoFailure, MediaReader, MediaWriter},
    types::{
        BlobDisposition, ChatPart, MessageAttachment, MessageDraft, NetworkState, Priority,
        RowContent, SendMessageInput, StagedAttachment,
    },
};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

mod bot_delivery;
mod cancellation;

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
        for _ in 0..2 {
            let preview = Arc::new(Mutex::new(Vec::new()));
            session
                .stream_viewer_original(
                    blob.blob_id.clone(),
                    Box::new(Writer(preview.clone())),
                    MediaCancellation::new(),
                )
                .await?;
            assert_eq!(*preview.lock().map_err(|_| "preview failed")?, data);
        }
        assert_eq!(
            session
                .media(blob.blob_id.clone(), MediaCancellation::new())
                .await?,
            data
        );
        let link = session
            .media_link(blob.blob_id.clone(), BlobDisposition::Inline, None)
            .await?;
        check_link_lifetime(&link).await?;
        let short = session
            .media_link(blob.blob_id, BlobDisposition::Inline, Some(3))
            .await?;
        let issued = short.metadata()?;
        assert!(
            short
                .renewed_url(MediaCancellation::new())
                .await?
                .contains("?ticket=")
        );
        let renewed = short.metadata()?;
        assert!(renewed.expires_at_ms > issued.expires_at_ms);
        assert_eq!(renewed.revision, "1");
        short.cancel();
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}

async fn check_link_lifetime(link: &MediaLink) -> TestResult {
    assert_eq!(link.metadata()?.revision, "0");
    assert!(link.current_url().await?.contains("?ticket="));
    let original = link.metadata()?;
    assert_eq!(original.revision, "1");
    let expiry = link.expires_at_ms().await?;
    assert!(expiry > 0);
    assert_eq!(original.expires_at_ms, expiry);
    let token = MediaCancellation::new();
    let renewal = pending_read(|| link.renewed_url(token.clone())).await;
    assert_eq!(link.metadata()?, original);
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), link.expires_at_ms()).await??,
        expiry
    );
    token.cancel();
    assert_failure(renewal.await, FailureCode::OperationCancelled);
    assert_eq!(link.expires_at_ms().await?, expiry);
    assert_eq!(link.metadata()?, original);
    assert!(link.refresh().await?.contains("?ticket="));
    assert_eq!(link.metadata()?.revision, "2");
    assert!(link.expires_at_ms().await? >= expiry);
    let next = pending_read(|| link.renewed_url(MediaCancellation::new())).await;
    link.cancel();
    assert_failure(next.await, FailureCode::OperationCancelled);
    assert_failure(link.metadata(), FailureCode::OperationCancelled);
    assert_failure(link.expires_at_ms().await, FailureCode::OperationCancelled);
    assert_failure(link.current_url().await, FailureCode::OperationCancelled);
    Ok(())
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

#[tokio::test]
async fn offline_outbox_labels_survive_restart_without_exposing_bytes_or_reusing_another_messages_name()
-> TestResult {
    with_gateway(|client, id| async move {
        let device = Device::new()?;
        let (runtime, _) = device.open(NetworkState::Online).await?;
        let pairing = enroll(&runtime, &client, &id).await?;
        runtime.update_host(host(NetworkState::Offline)).await?;
        let session = runtime.activate(pairing).await?;
        let part = u128::MAX.to_string();
        for (message, name, size) in [("7", "fold/one.txt", 75), ("8", "two.txt", 90)] {
            session
                .enqueue(
                    SendMessageInput {
                        priority: Priority::Normal,
                        local_message_id: message.into(),
                        draft: MessageDraft {
                            text: String::new(),
                            attachments: vec![MessageAttachment::Staged {
                                attachment_id: part.clone(),
                            }],
                        },
                        reply_to: None,
                    },
                    vec![StagedAttachment {
                        local_message_id: message.into(),
                        attachment_id: part.clone(),
                        name: Some(name.into()),
                        mime: "text/plain".into(),
                        content: vec![73; size],
                    }],
                )
                .await?;
        }
        let snapshot = runtime.home_view().await?;
        assert!(!snapshot.contains("fold/"));
        assert!(!snapshot.contains("73,73"));
        let home: serde_json::Value = serde_json::from_str(&snapshot)?;
        let pending = &home["session"]["pending"];
        let first = &pending[0]["staged_files"][&part];
        assert_eq!(
            *first,
            serde_json::json!({"mime":"text/plain","size_bytes":75,"name":"one.txt"})
        );
        assert_eq!(pending[1]["staged_files"][&part]["name"], "two.txt");
        runtime.shutdown().await?;

        let (reopened, _) = device.open(NetworkState::Offline).await?;
        let pairing = reopened.pairings().await?.pop().ok_or("missing pairing")?;
        let session = reopened.activate(pairing).await?;
        let restored: serde_json::Value = serde_json::from_str(&reopened.home_view().await?)?;
        assert_eq!(&restored["session"]["pending"], pending);
        session.discard_unsent("7".into()).await?;
        let remaining: serde_json::Value = serde_json::from_str(&reopened.home_view().await?)?;
        assert_eq!(
            remaining["session"]["pending"],
            serde_json::json!([pending[1]])
        );
        reopened.shutdown().await?;
        Ok(())
    })
    .await
}
