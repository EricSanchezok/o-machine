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
        connected.next_reply(&format!("{path}/previews/thumbnail"), Reply::CorruptBody)?;
        assert_eq!(
            session.visible_photo_thumbnail(id.clone()).await,
            Err(RuntimeError::Protocol)
        );
        assert_eq!(session.clear_media_cache().await?, 0);

        // One HEAD and one thumbnail must be enough even for two visible references.
        connected.next_reply(&path, Reply::Forward)?;
        connected.next_reply(&format!("{path}/previews/thumbnail"), Reply::Forward)?;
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
async fn camera_stills_work_in_drafts_the_library_and_offline_without_optimizing_the_original()
-> TestResult {
    let bytes = include_bytes!("../../../../../../crates/raster/tests/fixtures/photo.heic");
    with_responses(async |connected| {
        let id = connected
            .admin
            .blobs()
            .upload(BlobData::new(
                "image/heif",
                Some("phone.heif".into()),
                bytes.to_vec(),
            ))
            .await?
            .id;
        let session = &connected.session;
        let path = format!("{PATH_BLOBS}/{id}");
        connected.next_reply(&path, Reply::Forward)?;
        connected.next_reply(&path, Reply::Reject(StatusCode::FORBIDDEN))?;
        let tile = session
            .derived_photo_thumbnail(id.clone())
            .await?
            .ok_or("missing library tile")?;
        assert_eq!(image::load_from_memory(&tile)?.width(), 384);
        // The request following HEAD must use the thumbnail route, never an original read.
        assert!(session.media(id.clone()).await.is_err());
        let viewer = session
            .viewer_photo_preview(id.clone())
            .await?
            .ok_or("missing large preview")?;
        assert_eq!(image::load_from_memory(&viewer)?.width(), 640);
        assert_eq!(session.media(id.clone()).await?, bytes.as_slice());
        let mut offline = host();
        offline.network = NetworkState::Offline;
        connected.runtime.update_host(offline).await?;
        let local = connected.runtime.current_session().ok_or("lost session")?;
        assert_eq!(local.cached_photo_thumbnail(id.clone()).await?, Some(tile));
        assert_eq!(local.viewer_photo_preview(id).await?, Some(viewer));
        Ok(())
    })
    .await?;
    let draft = o_machine_roamie_core::runtime::photo_thumbnail(bytes.to_vec())
        .await?
        .ok_or("missing draft")?;
    assert_eq!(image::load_from_memory(&draft)?.width(), 384);
    Ok(())
}

#[tokio::test]
async fn a_cached_camera_original_can_fill_both_sizes_after_disconnect() -> TestResult {
    with_responses(async |connected| {
        let bytes = include_bytes!("../../../../../../crates/raster/tests/fixtures/photo.heic");
        let id = connected
            .admin
            .blobs()
            .upload(BlobData::new(
                "image/jpeg",
                Some("old.jpg".into()),
                bytes.to_vec(),
            ))
            .await?
            .id;
        connected.session.media(id.clone()).await?;
        let mut offline = host();
        offline.network = NetworkState::Offline;
        connected.runtime.update_host(offline).await?;
        let local = connected.runtime.current_session().ok_or("lost session")?;
        let tile = local
            .cached_photo_thumbnail(id.clone())
            .await?
            .ok_or("offline tile")?;
        let viewer = local
            .viewer_photo_preview(id.clone())
            .await?
            .ok_or("offline viewer")?;
        assert_eq!(image::load_from_memory(&tile)?.width(), 384);
        assert_eq!(image::load_from_memory(&viewer)?.width(), 640);
        assert_eq!(local.media(id).await?, bytes.as_slice());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn local_decode_budget_cannot_hide_an_available_server_thumbnail() -> TestResult {
    with_responses(async |connected| {
        // cjpeg -progressive on a solid 2304 x 1920 RGB PPM. Coefficients
        // and pixels cost 67.5 MiB, between the mobile and gateway budgets.
        let bytes = include_bytes!("../../fixtures/progressive-photo.jpg");
        let id = connected
            .admin
            .blobs()
            .upload(BlobData::new("image/jpeg", None, bytes.to_vec()))
            .await?
            .id;
        let session = &connected.session;
        session.media(id.clone()).await?;
        assert_eq!(session.cached_photo_thumbnail(id.clone()).await?, None);
        let path = format!("{PATH_BLOBS}/{id}");
        connected.next_reply(&path, Reply::LegacyHead)?;
        connected.next_reply(&path, Reply::Reject(StatusCode::FORBIDDEN))?;
        assert_eq!(session.visible_photo_thumbnail(id.clone()).await?, None);
        // No repeated download of the original, even for a visible timeline row.
        assert_eq!(
            session.derived_photo_thumbnail(id.clone()).await,
            Err(RuntimeError::PermissionDenied)
        );
        let tile = session
            .derived_photo_thumbnail(id.clone())
            .await?
            .ok_or("missing online preview")?;
        assert_eq!(image::load_from_memory(&tile)?.width(), 384);
        assert_eq!(
            session.cached_photo_thumbnail(id.clone()).await?,
            Some(tile)
        );
        assert_eq!(session.media(id).await?, bytes.as_slice());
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
            ("image/heic", 33),
            ("image/avif", 34),
            ("image/png", 8 * 1024 * 1024 + 1),
        ] {
            let id = connected
                .admin
                .blobs()
                .upload(BlobData::new(mime, None, vec![7; length]))
                .await?
                .id;
            let path = format!("{PATH_BLOBS}/{id}");
            connected.next_reply(&path, Reply::LegacyHead)?;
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
        let held = connected.hold_reply(&format!("{path}/previews/thumbnail"), Reply::Forward)?;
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

#[tokio::test]
async fn library_does_not_fall_back_to_legacy_originals_but_a_timeline_tile_can() -> TestResult {
    with_responses(async |connected| {
        let id = upload_photo(&connected, 100).await?;
        let path = format!("{PATH_BLOBS}/{id}");
        let session = &connected.session;
        connected.next_reply(&path, Reply::LegacyHead)?;
        connected.next_reply(&path, Reply::Reject(StatusCode::FORBIDDEN))?;
        assert!(session.derived_photo_thumbnail(id.clone()).await?.is_none());
        assert_eq!(session.clear_media_cache().await?, 0);
        assert_eq!(
            session.derived_photo_thumbnail(id.clone()).await,
            Err(RuntimeError::PermissionDenied)
        );
        connected.next_reply(&path, Reply::LegacyHead)?;
        let preview = session
            .visible_photo_thumbnail(id.clone())
            .await?
            .ok_or("missing legacy photo")?;
        assert_eq!(
            session.derived_photo_thumbnail(id.clone()).await?,
            Some(preview)
        );
        assert!(session.viewer_photo_preview(id).await?.is_none());
        assert_eq!(session.clear_media_cache().await?, 2);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn preview_sizes_coalesce_independently_and_only_an_original_can_satisfy_export() -> TestResult
{
    with_responses(async |connected| {
        let id = upload_photo(&connected, 1400).await?;
        let path = format!("{PATH_BLOBS}/{id}");
        let session = &connected.session;
        let tiny = session
            .derived_photo_thumbnail(id.clone())
            .await?
            .ok_or("no thumbnail")?;
        let viewer_path = format!("{path}/previews/viewer");
        connected.next_reply(&viewer_path, Reply::Forward)?;
        connected.next_reply(&viewer_path, Reply::Reject(StatusCode::NOT_FOUND))?;
        let (left, right) = tokio::join!(
            session.viewer_photo_preview(id.clone()),
            session.viewer_photo_preview(id.clone())
        );
        let large = left?.ok_or("no viewer image")?;
        assert_eq!(right?.as_ref(), Some(&large));
        assert_eq!(image::load_from_memory(&tiny)?.width(), 384);
        assert_eq!(image::load_from_memory(&large)?.width(), 1280);
        connected.next_reply(&path, Reply::Forward)?;
        connected.next_reply(&path, Reply::Reject(StatusCode::NOT_FOUND))?;
        let (first, second) = tokio::join!(session.media(id.clone()), session.media(id.clone()));
        let original = first?;
        assert_eq!(second?, original);
        assert_eq!(BlobId::from_content(&original), id);
        assert_eq!(image::load_from_memory(&original)?.width(), 1400);
        let mut offline = host();
        offline.network = NetworkState::Offline;
        connected.runtime.update_host(offline).await?;
        let local = connected.runtime.current_session().ok_or("lost session")?;
        assert_eq!(local.viewer_photo_preview(id.clone()).await?, Some(large));
        assert_eq!(local.derived_photo_thumbnail(id).await?, Some(tiny));
        assert_eq!(local.clear_media_cache().await?, 3);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn concurrent_sizes_share_inspection_only_while_a_transfer_is_active() -> TestResult {
    with_responses(async |connected| {
        let id = upload_photo(&connected, 1400).await?;
        let path = format!("{PATH_BLOBS}/{id}");
        connected.next_reply(&path, Reply::Forward)?;
        connected.next_reply(&path, Reply::Reject(StatusCode::FORBIDDEN))?;
        let held = connected.hold_reply(&format!("{path}/previews/viewer"), Reply::Forward)?;
        let handle = connected.session.clone();
        let requested = id.clone();
        let viewer = tokio::spawn(async move { handle.viewer_photo_preview(requested).await });
        held.arrived.await?;
        let session = &connected.session;
        let small = session
            .derived_photo_thumbnail(id.clone())
            .await?
            .ok_or("missing thumbnail")?;
        assert_eq!(image::load_from_memory(&small)?.width(), 384);
        let _ = held.release.send(());
        let large = viewer.await??.ok_or("missing viewer preview")?;
        assert_eq!(image::load_from_memory(&large)?.width(), 1280);
        assert_eq!(session.clear_media_cache().await?, 2);
        assert_eq!(
            session.derived_photo_thumbnail(id).await,
            Err(RuntimeError::PermissionDenied)
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_temporary_proxy_failure_preserves_the_photo_and_the_pairing() -> TestResult {
    with_responses(async |connected| {
        let id = upload_photo(&connected, 512).await?;
        let path = format!("{PATH_BLOBS}/{id}");
        let session = &connected.session;
        let thumb = session.derived_photo_thumbnail(id.clone()).await?;
        assert!(thumb.is_some());
        connected.next_reply(
            &format!("{path}/previews/viewer"),
            Reply::WithoutIdentity(StatusCode::SERVICE_UNAVAILABLE),
        )?;
        assert_eq!(
            session.viewer_photo_preview(id.clone()).await,
            Err(RuntimeError::Interrupted)
        );
        assert_eq!(session.cached_photo_thumbnail(id.clone()).await?, thumb);
        connected.next_reply(&path, Reply::WithoutIdentity(StatusCode::BAD_GATEWAY))?;
        assert_eq!(
            session.viewer_photo_preview(id.clone()).await,
            Err(RuntimeError::Interrupted)
        );
        assert!(session.viewer_photo_preview(id).await?.is_some());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn cached_unsupported_original_does_not_trigger_another_download_even_offline() -> TestResult
{
    with_responses(async |connected| {
        let id = connected
            .admin
            .blobs()
            .upload(BlobData::new("image/webp", None, vec![4, 5, 6]))
            .await?
            .id;
        connected.session.media(id.clone()).await?;
        let path = format!("{PATH_BLOBS}/{id}");
        connected.next_reply(&path, Reply::Reject(StatusCode::FORBIDDEN))?;
        assert_eq!(
            connected
                .session
                .visible_photo_thumbnail(id.clone())
                .await?,
            None
        );
        assert_eq!(
            connected
                .session
                .derived_photo_thumbnail(id.clone())
                .await?,
            None
        );
        let mut offline = host();
        offline.network = NetworkState::Offline;
        connected.runtime.update_host(offline).await?;
        let local = connected
            .runtime
            .current_session()
            .ok_or("missing session")?;
        assert_eq!(local.visible_photo_thumbnail(id).await?, None);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_corrupt_original_never_suppresses_a_fresh_viewer_preview() -> TestResult {
    with_responses(async |connected| {
        let id = upload_photo(&connected, 58).await?;
        connected.session.media(id.clone()).await?;
        let database = rusqlite::Connection::open(
            connected
                .layout
                .cache_directory()
                .join("roamie/media.sqlite3"),
        )?;
        database.execute(
            "UPDATE media_cache SET content = X'1234' WHERE rendition='original'",
            [],
        )?;
        let image = connected
            .session
            .viewer_photo_preview(id)
            .await?
            .ok_or("missing replacement preview")?;
        assert_eq!(image::load_from_memory(&image)?.width(), 58);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn viewer_rejects_a_pairing_retired_by_another_process() -> TestResult {
    use o_machine_roamie_core::storage::{LocalStore, StorageError};
    with_responses(async |connected| {
        let id = upload_photo(&connected, 42).await?;
        connected.session.media(id.clone()).await?;
        let mut other = LocalStore::open(&connected.layout)?;
        let pairing = other.pairings()?.pop().ok_or("missing pairing")?;
        let _ = other.remove_pairing(&pairing, &crate::harness::DeviceVault::default())?;
        assert_eq!(
            connected.session.viewer_photo_preview(id).await,
            Err(RuntimeError::Storage(StorageError::PairingRemoved))
        );
        Ok(())
    })
    .await
}
