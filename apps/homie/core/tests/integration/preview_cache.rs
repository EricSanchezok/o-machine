// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Count real HTTP reads independently of the server's decoded-image cache.

use crate::{
    TestResult,
    harness::{HomieTestRig, wait_for_connected},
};
use o_machine_homie_core::contract::{AttachmentQuery, BlobPreviewInput, PreviewSize};
use proto::event::BlobData;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[tokio::test]
async fn concurrent_tiles_and_viewer_share_verified_bytes_only_in_the_issuing_session() -> TestResult
{
    let requests = Arc::new(AtomicUsize::new(0));
    let rig = HomieTestRig::counting_blob_reads(Arc::clone(&requests)).await?;
    let (_root, runtime, mut events) = rig.pair_fresh_homie("cache").await?;
    let photo = include_bytes!("../../../../../crates/raster/tests/fixtures/photo.heic");
    let original = rig
        .admin_client()?
        .blobs()
        .upload(BlobData::new("image/heic", None, photo.to_vec()))
        .await?;
    let mut input = BlobPreviewInput {
        session: runtime
            .chat_attachments(&AttachmentQuery::default())
            .await?
            .session,
        blob_id: original.id.to_string(),
        size: PreviewSize::Thumbnail,
    };
    let thumbnail = runtime.blob_preview_url(&input)?;
    let path = &thumbnail[thumbnail.find("/v1/blobs/").ok_or("no path")?..];
    let (left, right) = tokio::join!(
        runtime.fetch_protocol_blob("GET", path, None),
        runtime.fetch_protocol_blob("GET", path, None)
    );
    assert_eq!(left.status, 200);
    assert_eq!(left.body, right.body);
    assert_eq!(image::guess_format(&left.body)?, image::ImageFormat::Jpeg);
    assert_eq!(image::load_from_memory(&left.body)?.width(), 384);
    assert_eq!(
        requests.load(Ordering::SeqCst),
        2,
        "one inspection and one thumbnail"
    );
    assert_eq!(runtime.blob_preview_url(&input)?, thumbnail);
    assert_eq!(
        runtime.fetch_protocol_blob("HEAD", path, None).await.status,
        200
    );
    input.size = PreviewSize::Viewer;
    let viewer = runtime.blob_preview_url(&input)?;
    let large = &viewer[viewer.find("/v1/blobs/").ok_or("no viewer path")?..];
    assert_eq!(
        runtime.fetch_protocol_blob("GET", large, None).await.status,
        200
    );
    assert_eq!(
        requests.load(Ordering::SeqCst),
        3,
        "a single additional viewer GET"
    );
    runtime.reconnect_machine()?;
    wait_for_connected(&runtime, &mut events).await?;
    assert_eq!(
        runtime.fetch_protocol_blob("GET", path, None).await.status,
        403
    );
    input.session = runtime
        .chat_attachments(&AttachmentQuery::default())
        .await?
        .session;
    let fresh = runtime.blob_preview_url(&input)?;
    let next = &fresh[fresh.find("/v1/blobs/").ok_or("no refreshed path")?..];
    assert_eq!(
        runtime.fetch_protocol_blob("GET", next, None).await.status,
        200
    );
    assert_eq!(requests.load(Ordering::SeqCst), 5, "no cross-session reuse");
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn retry_missing_photo_but_share_a_stable_unsupported_result() -> TestResult {
    let requests = Arc::new(AtomicUsize::new(0));
    let rig = HomieTestRig::counting_blob_reads(Arc::clone(&requests)).await?;
    let (_root, runtime, _events) = rig.pair_fresh_homie("retry").await?;
    let mut buffer = std::io::Cursor::new(Vec::new());
    image::RgbImage::new(32, 16).write_to(&mut buffer, image::ImageFormat::Png)?;
    let bytes = buffer.into_inner();
    let mut input = BlobPreviewInput {
        session: runtime
            .chat_attachments(&AttachmentQuery::default())
            .await?
            .session,
        blob_id: proto::BlobId::from_content(&bytes).to_string(),
        size: PreviewSize::Thumbnail,
    };
    let url = runtime.blob_preview_url(&input)?;
    let path = &url[url.find("/v1/blobs/").ok_or("no path")?..];
    assert_eq!(
        runtime.fetch_protocol_blob("GET", path, None).await.status,
        404
    );
    let admin = rig.admin_client()?;
    let source = admin
        .blobs()
        .upload(BlobData::new("image/png", None, bytes))
        .await?;
    assert_eq!(source.id.as_str(), input.blob_id);
    assert_eq!(
        runtime.fetch_protocol_blob("GET", path, None).await.status,
        200
    );

    let text = admin
        .blobs()
        .upload(BlobData::new("text/plain", None, "hello"))
        .await?;
    input.blob_id = text.id.to_string();
    let url = runtime.blob_preview_url(&input)?;
    let path = &url[url.find("/v1/blobs/").ok_or("no path")?..];
    assert_eq!(
        runtime.fetch_protocol_blob("GET", path, None).await.status,
        404
    );
    let before = requests.load(Ordering::SeqCst);
    assert_eq!(
        runtime.fetch_protocol_blob("GET", path, None).await.status,
        404
    );
    assert_eq!(
        before,
        requests.load(Ordering::SeqCst),
        "stable no-preview result"
    );
    runtime.shutdown().await;
    Ok(())
}
