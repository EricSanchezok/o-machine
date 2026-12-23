// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Exercise automatic conversation previews through the real media endpoint.

use super::{
    faults::{Connected, Reply, with_responses},
    host,
};
use crate::harness::TestResult;
use axum::http::StatusCode;
use gateway::protocol::PATH_BLOBS;
use o_machine_roamie_core::{
    RoamieError, contract::lifecycle::NetworkState, runtime::RuntimeError,
};
use proto::{BlobId, event::BlobData};

async fn upload_photo(connected: &Connected, edge: u32) -> TestResult<BlobId> {
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgba8(edge, edge).write_to(&mut png, image::ImageFormat::Png)?;
    Ok(connected
        .admin
        .blobs()
        .upload(BlobData::new("image/png", None, png.into_inner()))
        .await?
        .id)
}

#[tokio::test]
async fn visible_photos_fill_the_cache_once_then_render_offline() -> TestResult {
    with_responses(async |connected| {
        let id = upload_photo(&connected, 480).await?;
        let session = &connected.session;
        assert!(session.cached_photo_thumbnail(id.clone()).await?.is_none());

        let path = format!("{PATH_BLOBS}/{id}");
        connected.next_reply(&path, Reply::Forward)?;
        connected.next_reply(&path, Reply::CorruptBody)?;
        assert_eq!(
            session.visible_photo_thumbnail(id.clone()).await,
            Err(RuntimeError::Protocol)
        );
        assert_eq!(session.clear_media_cache().await?, 0);

        // One HEAD and one range must be enough even for two visible references.
        connected.next_reply(&path, Reply::Forward)?;
        connected.next_reply(&path, Reply::Forward)?;
        connected.next_reply(&path, Reply::Reject(StatusCode::NOT_FOUND))?;
        let (first, second) = tokio::join!(
            session.visible_photo_thumbnail(id.clone()),
            session.visible_photo_thumbnail(id.clone())
        );
        let first = first?.ok_or("missing inline preview on a cold cache")?;
        assert_eq!(second?.as_ref(), Some(&first));
        let decoded = image::load_from_memory(&first)?;
        assert_eq!((decoded.width(), decoded.height()), (384, 384));
        let mut offline = host();
        offline.network = NetworkState::Offline;
        connected.runtime.update_host(offline).await?;
        let local = connected.runtime.current_session().ok_or("lost session")?;
        assert_eq!(
            local.visible_photo_thumbnail(id.clone()).await?,
            Some(first)
        );
        assert_eq!(local.clear_media_cache().await?, 1);
        assert!(local.visible_photo_thumbnail(id).await.is_err());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn automatic_previews_skip_empty_non_image_and_oversized_sources_before_any_range()
-> TestResult {
    with_responses(async |connected| {
        for (mime, length) in [
            ("image/png", 0),
            ("application/octet-stream", 32),
            ("image/png", 8 * 1024 * 1024 + 1),
        ] {
            let id = connected
                .admin
                .blobs()
                .upload(BlobData::new(mime, None, vec![7; length]))
                .await?
                .id;
            let path = format!("{PATH_BLOBS}/{id}");
            connected.next_reply(&path, Reply::Forward)?;
            connected.next_reply(&path, Reply::Reject(StatusCode::NOT_FOUND))?;
            assert_eq!(
                connected
                    .session
                    .visible_photo_thumbnail(id.clone())
                    .await?,
                None
            );
            // The rejection is still queued for the next HEAD, so no range was fetched.
            assert!(connected.session.visible_photo_thumbnail(id).await.is_err());
            assert_eq!(connected.session.clear_media_cache().await?, 0);
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn an_obsolete_photo_read_cannot_publish_to_a_replacement_session() -> TestResult {
    with_responses(async |connected| {
        let id = connected
            .admin
            .blobs()
            .upload(BlobData::new("image/png", None, vec![2; 32]))
            .await?
            .id;
        let path = format!("{PATH_BLOBS}/{id}");
        connected.next_reply(&path, Reply::Forward)?;
        let held = connected.hold_reply(&path, Reply::Forward)?;
        let handle = connected.session.clone();
        let download = tokio::spawn(async move { handle.visible_photo_thumbnail(id).await });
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
async fn a_slow_preview_leaves_the_cache_decoder_and_explicit_opens_available() -> TestResult {
    with_responses(async |connected| {
        let warm = upload_photo(&connected, 30).await?;
        let slow = upload_photo(&connected, 40).await?;
        let other = upload_photo(&connected, 50).await?;
        let session = &connected.session;
        let expected = session
            .visible_photo_thumbnail(warm.clone())
            .await?
            .ok_or("warm preview")?;
        let path = format!("{PATH_BLOBS}/{slow}");
        connected.next_reply(&path, Reply::Reject(StatusCode::FORBIDDEN))?;
        assert_eq!(
            session.visible_photo_thumbnail(slow.clone()).await,
            Err(RuntimeError::PermissionDenied)
        );

        let held = connected.hold_reply(&path, Reply::Forward)?;
        let owner = session.clone();
        let pending = tokio::spawn(async move { owner.visible_photo_thumbnail(slow).await });
        held.arrived.await?;
        // No release until both actions finish. Holding either shared resource
        // across the slow HEAD would deadlock this scenario.
        assert_eq!(session.visible_photo_thumbnail(warm).await?, Some(expected));
        session.stream_media(&other, |_| Ok(())).await?;
        pending.abort();
        assert!(matches!(pending.await, Err(error) if error.is_cancelled()));
        let _ = held.release.send(());
        assert_eq!(session.clear_media_cache().await?, 1);
        assert!(session.visible_photo_thumbnail(other).await?.is_some());
        Ok(())
    })
    .await
}
