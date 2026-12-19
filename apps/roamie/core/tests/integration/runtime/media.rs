// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Range and ticket tests use the SDK against a real blob store and an isolated HTTP listener.

use super::{
    enroll,
    faults::{Connected, Reply, with_responses},
    host, open, operator, wait_until,
};
use crate::{
    harness::{DeviceVault, TestResult, with_gateway},
    local_storage::{input, layout},
};
use gateway::protocol::{PATH_BLOBS, PATH_CONTROL};
use o_machine_roamie_core::{
    RoamieError,
    contract::{
        blob::MessageAttachment,
        chat::ChatPart,
        identifiers::{LocalAttachmentId, LocalMessageId},
        lifecycle::NetworkState,
    },
    runtime::{RuntimeError, prepare_photo},
    storage::StagedAttachment,
};
use proto::{BlobId, control::BlobDisposition, event::BlobData};
use std::{sync::Arc, time::Duration};

async fn upload(connected: &Connected, bytes: Vec<u8>) -> TestResult<BlobId> {
    Ok(connected
        .admin
        .blobs()
        .upload(BlobData::new("application/octet-stream", None, bytes))
        .await?
        .id)
}

#[tokio::test]
async fn range_progress_matches_delivered_bytes_and_corruption_never_enters_cache() -> TestResult {
    with_responses(async |connected| {
        let bytes = [vec![1; 512 * 1024], vec![2; 512 * 1024], vec![3; 19]].concat();
        let id = upload(&connected, bytes.clone()).await?;
        let session = &connected.session;
        let mut read = 0;
        let mut ranges = 0;
        session
            .stream_media(&id, |range| {
                assert_eq!(range.total_bytes, bytes.len());
                assert_eq!(range.offset, read);
                read += range.bytes.len();
                assert_eq!(range.bytes, &bytes[range.offset..read]);
                ranges += 1;
                Ok(())
            })
            .await?;
        assert!(ranges > 1);
        assert_eq!(read, bytes.len());
        assert_eq!(session.clear_media_cache().await?, 0);
        let path = format!("{PATH_BLOBS}/{id}");
        connected.next_reply(&path, Reply::Forward)?; // HEAD
        connected.next_reply(&path, Reply::Forward)?;
        connected.next_reply(&path, Reply::CorruptBody)?;
        assert_eq!(session.media(id.clone()).await, Err(RuntimeError::Protocol));
        assert_eq!(session.clear_media_cache().await?, 0);
        assert_eq!(session.media(id).await?, bytes);
        assert_eq!(session.clear_media_cache().await?, 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn cancelling_a_download_after_the_first_range_never_publishes_partial_bytes() -> TestResult {
    with_responses(async |connected| {
        let id = upload(&connected, vec![8; 750_000]).await?;
        let path = format!("{PATH_BLOBS}/{id}");
        connected.next_reply(&path, Reply::Forward)?;
        connected.next_reply(&path, Reply::Forward)?;
        let held = connected.hold_reply(&path, Reply::Forward)?;
        let session = connected.session.clone();
        let download = tokio::spawn(async move { session.media(id).await });
        held.arrived.await?;
        connected.runtime.on_network_path_changed().await?;
        assert_eq!(download.await?, Err(RoamieError::StaleSession.into()));
        let _ = held.release.send(());
        let fresh = connected
            .runtime
            .current_session()
            .ok_or("missing replacement")?;
        assert_eq!(fresh.clear_media_cache().await?, 0);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn renderer_receives_working_renewed_tickets_and_cannot_cross_a_switch() -> TestResult {
    with_responses(async |connected| {
        let content = b"private media";
        let id = upload(&connected, content.to_vec()).await?;
        let session = &connected.session;
        let mut link = session
            .media_link(id.clone(), BlobDisposition::Inline, Some(1))
            .await?;
        let initial_expiry = link.expires_at_ms();
        let initial = link.current_url().await?.to_owned();
        assert!(initial.starts_with(&format!(
            "{}{PATH_BLOBS}/{id}?ticket=",
            connected.admin.active_endpoint()
        )));
        assert!(!format!("{link:?}").contains("ticket="));
        assert!(!serde_json::to_string(&session.snapshot().await?)?.contains("ticket="));
        let renewed = link.renewed_url().await?;
        if initial == renewed {
            return Err("the renderer received an unchanged ticket".into());
        }
        let renderer = reqwest::Client::builder().no_proxy().build()?;
        // A renderer has only the URL. Never forward its error (which can include that URL).
        let response = renderer
            .get(renewed)
            .send()
            .await
            .map_err(|_| "ticket request failed")?;
        assert!(response.status().is_success());
        assert_eq!(
            &response.bytes().await.map_err(|_| "ticket read failed")?[..],
            content
        );
        assert!(link.expires_at_ms() > initial_expiry);
        let mut waiting = session
            .media_link(id, BlobDisposition::Attachment, None)
            .await?;
        let mut next = Box::pin(waiting.renewed_url());
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut next)
                .await
                .is_err()
        );
        session.end().await?;
        assert!(matches!(
            next.await,
            Err(RuntimeError::Domain(RoamieError::StaleSession))
        ));
        assert!(matches!(
            link.current_url().await,
            Err(RuntimeError::Domain(RoamieError::StaleSession))
        ));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn invalid_paths_and_denied_renewal_leave_chat_available() -> TestResult {
    with_responses(async |connected| {
        let session = &connected.session;
        for segment in ["../control", "blob?ticket=other", "bad%2fpath", "#fragment"] {
            let id = BlobId::new(segment)?;
            assert_eq!(
                session.media(id.clone()).await,
                Err(RoamieError::InvalidAttachment.into())
            );
            assert!(matches!(
                session.media_link(id, BlobDisposition::Inline, None).await,
                Err(RuntimeError::Domain(RoamieError::InvalidAttachment))
            ));
        }
        let id = upload(&connected, vec![1]).await?;
        let mut link = session
            .media_link(id, BlobDisposition::Inline, None)
            .await?;
        connected.next_reply(
            PATH_CONTROL,
            Reply::Reject(axum::http::StatusCode::FORBIDDEN),
        )?;
        assert!(matches!(
            link.refresh().await,
            Err(RuntimeError::PermissionDenied)
        ));
        connected.next_reply(
            PATH_CONTROL,
            Reply::Reject(axum::http::StatusCode::FORBIDDEN),
        )?;
        assert!(matches!(
            link.current_url().await,
            Err(RuntimeError::PermissionDenied)
        ));
        session.model_choices().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn offline_photo_and_original_file_keep_distinct_bytes_across_restart() -> TestResult {
    with_gateway(|client, id| async move {
        let root = tempfile::tempdir()?;
        let dirs = layout(root.path())?;
        let vault = Arc::new(DeviceVault::default());
        let runtime = open(&dirs, vault.clone(), host()).await?;
        let admin = operator(&client, &id)?;
        let pairing = enroll(&runtime, &admin, sdk::CreatePairingRequest::full(None)).await?;
        let mut offline = host();
        offline.network = NetworkState::Offline;
        runtime.update_host(offline).await?;
        let session = runtime.activate(&pairing).await?;
        let local = LocalMessageId::new(1)?;
        let mut draft = input(local);
        draft.draft.text.clear();
        let mut original = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut original, 3072, 32);
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_compression(png::Compression::NoCompression);
            let mut writer = encoder.write_header()?;
            writer.write_image_data(&vec![80; 3072 * 32 * 3])?;
            writer.finish()?;
        }
        let mut parts = Vec::new();
        for index in [1, 2] {
            let attachment_id = LocalAttachmentId::new(index)?;
            draft
                .draft
                .attachments
                .push(MessageAttachment::Staged { attachment_id });
            let part = StagedAttachment {
                local_message_id: local,
                attachment_id,
                name: Some("sample.png".into()),
                mime: "image/png".into(),
                content: original.clone(),
            };
            parts.push(if index == 1 {
                prepare_photo(part).await?
            } else {
                part
            });
        }
        let prepared = parts[0].content.clone();
        assert!(prepared.len() < original.len());
        session.enqueue(draft, parts).await?;
        runtime.shutdown().await?;
        let reopened = open(&dirs, vault, host()).await?;
        let session = reopened.activate(&pairing).await?;
        let snapshot = wait_until(&reopened, |s| {
            s.chat.messages.len() == 1 && s.chat.outbox.is_empty()
        })
        .await?;
        let [
            ChatPart::Blob { blob: photo },
            ChatPart::Blob { blob: file },
        ] = snapshot.chat.messages[0].parts.as_slice()
        else {
            return Err("missing attachment after restart".into());
        };
        assert_eq!(photo.mime, "image/jpeg");
        assert_eq!(photo.name.as_deref(), Some("sample.jpg"));
        assert_eq!(file.mime, "image/png");
        assert_eq!(file.name.as_deref(), Some("sample.png"));
        assert_eq!(session.media(photo.blob_id.clone()).await?, prepared);
        assert_eq!(session.media(file.blob_id.clone()).await?, original);
        reopened.shutdown().await?;
        Ok(())
    })
    .await
}
