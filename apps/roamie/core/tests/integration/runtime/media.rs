// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Read bounded ranges and recover offline attachments with a real blob store.

use super::{
    enroll,
    faults::{Reply, with_responses},
    host, open, operator, wait_until,
};
use crate::{
    harness::{DeviceVault, TestResult, with_gateway},
    local_storage::{input, layout},
};
use gateway::protocol::PATH_BLOBS;
use o_machine_roamie_core::{
    RoamieError,
    contract::{
        blob::MessageAttachment,
        chat::ChatPart,
        identifiers::{LocalAttachmentId, LocalMessageId},
        lifecycle::NetworkState,
    },
    runtime::{RuntimeError, photo_thumbnail, prepare_photo},
    storage::StagedAttachment,
};
use std::sync::Arc;

#[tokio::test]
async fn range_progress_matches_delivered_bytes_and_corruption_never_enters_cache() -> TestResult {
    with_responses(async |connected| {
        let bytes = [vec![1; 512 * 1024], vec![2; 512 * 1024], vec![3; 19]].concat();
        let id = connected.upload_blob(bytes.clone()).await?;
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
async fn previews_cache_only_successful_small_transfers_and_replay_offline_in_ranges() -> TestResult
{
    with_responses(async |connected| {
        let session = &connected.session;
        let large = 8 * 1024 * 1024 + 1;
        let large_id = connected.upload_blob(vec![7; large]).await?;
        let mut received = 0;
        session
            .stream_preview(large_id, |chunk| {
                assert_eq!(received, chunk.offset);
                assert_eq!(chunk.total_bytes, large);
                assert!(chunk.bytes.len() <= 512 * 1024);
                received += chunk.bytes.len();
                Ok(())
            })
            .await?;
        assert_eq!(received, large);
        assert_eq!(session.clear_media_cache().await?, 0);

        let expected = [vec![1; 512 * 1024], vec![2; 109]].concat();
        let id = connected.upload_blob(expected.clone()).await?;
        assert!(
            session
                .stream_preview(id.clone(), |_| {
                    Err(std::io::Error::other("full volume"))
                })
                .await
                .is_err()
        );
        assert_eq!(session.clear_media_cache().await?, 0);
        let path = format!("{PATH_BLOBS}/{id}");
        connected.next_reply(&path, Reply::Forward)?;
        connected.next_reply(&path, Reply::Forward)?;
        connected.next_reply(&path, Reply::CorruptBody)?;
        assert_eq!(
            session.stream_preview(id.clone(), |_| Ok(())).await,
            Err(RuntimeError::Protocol)
        );
        assert_eq!(session.clear_media_cache().await?, 0);

        session.stream_preview(id.clone(), |_| Ok(())).await?;
        let mut offline = host();
        offline.network = NetworkState::Offline;
        connected.runtime.update_host(offline).await?;
        let local = connected.runtime.current_session().ok_or("lost session")?;
        let mut replay = Vec::new();
        local
            .stream_preview(id.clone(), |chunk| {
                assert_eq!(chunk.offset, replay.len());
                assert!(chunk.bytes.len() <= 512 * 1024);
                replay.extend_from_slice(chunk.bytes);
                Ok(())
            })
            .await?;
        assert_eq!(replay, expected);
        assert_eq!(local.clear_media_cache().await?, 1);
        assert!(
            local
                .stream_preview(id, |_| panic!("uncached offline read"))
                .await
                .is_err()
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn cancelling_a_download_after_the_first_range_never_publishes_partial_bytes() -> TestResult {
    with_responses(async |connected| {
        let id = connected.upload_blob(vec![8; 750_000]).await?;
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
        assert_eq!(
            reopened.media_cache_bytes(pairing.instance_id()).await?,
            (original.len() + prepared.len()) as u64
        );
        let preview = session
            .cached_photo_thumbnail(photo.blob_id.clone())
            .await?
            .ok_or("missing verified preview")?;
        let decoded = image::load_from_memory(&preview)?;
        assert_eq!(decoded.width(), 384);
        assert!(decoded.height() < decoded.width());
        assert_eq!(session.media(photo.blob_id.clone()).await?, prepared);
        assert_eq!(session.media(file.blob_id.clone()).await?, original);
        assert!(
            reopened
                .clear_media_cache("another pairing".into())
                .await
                .is_err()
        );
        assert_eq!(reopened.clear_media_cache(pairing.instance_id()).await?, 2);
        assert_eq!(reopened.media_cache_bytes(pairing.instance_id()).await?, 0);
        assert!(
            session
                .cached_photo_thumbnail(photo.blob_id.clone())
                .await?
                .is_none()
        );
        assert_eq!(reopened.media_cache_bytes(pairing.instance_id()).await?, 0);
        reopened.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn local_thumbnail_skips_invalid_and_unbounded_images_without_stretching_small_sources()
-> TestResult {
    for bytes in [
        vec![],
        b"not a photo".to_vec(),
        vec![0; 8 * 1024 * 1024 + 1],
    ] {
        assert!(photo_thumbnail(bytes).await?.is_none());
    }
    let mut source = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgba8(23, 37).write_to(&mut source, image::ImageFormat::Png)?;
    let thumbnail = photo_thumbnail(source.into_inner())
        .await?
        .ok_or("missing local preview")?;
    let decoded = image::load_from_memory(&thumbnail)?;
    assert_eq!((decoded.width(), decoded.height()), (23, 37));
    assert!(decoded.color().has_alpha());
    Ok(())
}
