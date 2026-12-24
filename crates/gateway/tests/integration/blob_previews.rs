// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::io::Cursor;

use gateway::{
    ClientConfig, GatewayError, OMachineClient,
    protocol::{
        BlobPreview, HEADER_BLOB_PREVIEW_SIZE, HEADER_BLOB_PREVIEW_VERSION, HEADER_BLOB_SOURCE,
    },
};
use image::{DynamicImage, ImageFormat};
use proto::{BlobId, event::BlobData};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::TcpListener,
};

use crate::{
    TestResult,
    harness::{GatewayTestRig, TOKEN_CONTROL},
};

#[tokio::test]
async fn authorized_previews_are_bounded_and_never_replace_the_original() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let client = rig.client(TOKEN_CONTROL)?;
    let mut original = Cursor::new(Vec::new());
    DynamicImage::new_rgb8(1600, 1200).write_to(&mut original, ImageFormat::Png)?;
    let bytes = original.into_inner();
    let receipt = client
        .blobs()
        .upload(BlobData::new(
            "image/png",
            Some("image.png".to_owned()),
            bytes.clone(),
        ))
        .await?;
    let id = &receipt.id;
    let info = client.blobs().inspect(id).await?;
    assert!(info.supports_previews);
    assert_eq!(info.metadata.size_bytes, bytes.len() as u64);
    let api = client.blobs();
    let (left, right) = tokio::join!(
        api.download_preview(id, BlobPreview::Thumbnail),
        api.download_preview(id, BlobPreview::Thumbnail)
    );
    let thumb = left?.ok_or("missing thumbnail")?;
    assert_eq!(thumb.bytes, right?.ok_or("missing duplicate")?.bytes);
    let viewer = api
        .download_preview(id, BlobPreview::Viewer)
        .await?
        .ok_or("missing preview")?;
    for (part, width, height) in [(thumb, 384, 288), (viewer, 1280, 960)] {
        assert_eq!(part.mime, "image/jpeg");
        let image = image::load_from_memory(&part.bytes)?;
        assert_eq!((image.width(), image.height()), (width, height));
    }
    let denied = rig
        .client("untrusted")?
        .blobs()
        .download_preview(id, BlobPreview::Thumbnail)
        .await;
    assert!(matches!(denied, Err(GatewayError::Unauthorized(_))));
    assert_eq!(api.download(id).await?.bytes.as_ref(), bytes.as_slice());
    assert_eq!(api.head(id).await?.pinned, info.metadata.pinned);
    Ok(())
}

#[tokio::test]
async fn camera_stills_keep_original_bytes_and_publish_standard_renditions() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let client = rig.client(TOKEN_CONTROL)?;
    let api = client.blobs();
    let photo = include_bytes!("../../../raster/tests/fixtures/photo.heic").as_slice();
    let avif = include_bytes!("../../../raster/tests/fixtures/alpha.avif").as_slice();
    let large_alpha = include_bytes!("../../../raster/tests/fixtures/large-alpha.avif").as_slice();
    for (mime, data, expected, edge) in [
        ("image/heic", photo, "image/jpeg", 384),
        ("image/avif", avif, "image/png", 64),
        ("image/avif", large_alpha, "image/png", 384),
    ] {
        let id = api
            .upload(BlobData::new(mime, None, data.to_vec()))
            .await?
            .id;
        let preview = api
            .download_preview(&id, BlobPreview::Thumbnail)
            .await?
            .ok_or("missing camera thumbnail")?;
        assert_eq!(preview.mime, expected);
        let pixels = image::load_from_memory(&preview.bytes)?.into_rgba8();
        assert_eq!(pixels.width(), edge);
        assert!(pixels.get_pixel(0, 0)[0] > 220);
        let right = pixels.get_pixel(edge - 1, 0);
        assert!(right[2] > 220);
        assert_eq!(right[3] < 100, mime == "image/avif");
        assert_eq!(api.download(&id).await?.bytes.as_ref(), data);
    }
    // Some camera intents label their output JPEG regardless of the returned bytes.
    let source = include_bytes!("../../../raster/tests/fixtures/large.heic");
    let id = api
        .upload(BlobData::new(
            "image/jpeg",
            Some("photo.jpg".into()),
            source.to_vec(),
        ))
        .await?
        .id;
    let preview = api
        .download_preview(&id, BlobPreview::Viewer)
        .await?
        .ok_or("missing viewer image")?;
    let image = image::load_from_memory(&preview.bytes)?;
    assert_eq!((image.width(), image.height()), (1280, 960));
    Ok(())
}

#[tokio::test]
async fn unsupported_and_malformed_images_offer_no_implicit_original() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let client = rig.client(TOKEN_CONTROL)?;
    let mut source = Cursor::new(Vec::new());
    DynamicImage::new_rgba8(8, 16).write_to(&mut source, ImageFormat::Png)?;
    let bytes = source.into_inner();
    let png = client
        .blobs()
        .upload(BlobData::new("image/png", None, bytes))
        .await?;
    let still = client
        .blobs()
        .download_preview(&png.id, BlobPreview::Viewer)
        .await?
        .ok_or("transparent still")?;
    assert_eq!(still.mime, "image/png");
    let decoded = image::load_from_memory(&still.bytes)?;
    assert_eq!((decoded.width(), decoded.height()), (8, 16));
    assert_eq!(decoded.into_rgba8()[(1, 1)][3], 0);
    for (mime, body) in [
        ("image/png", vec![0; 4096]),
        ("application/pdf", b"%PDF".to_vec()),
        ("image/gif", b"GIF89a".to_vec()),
    ] {
        let source = client
            .blobs()
            .upload(BlobData::new(mime, None, body))
            .await?;
        assert!(
            client
                .blobs()
                .download_preview(&source.id, BlobPreview::Thumbnail)
                .await?
                .is_none()
        );
    }
    Ok(())
}

#[tokio::test]
async fn legacy_head_and_misrouted_or_modified_images_are_distinguishable() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let client = OMachineClient::new(ClientConfig::new(
        format!("http://{}", listener.local_addr()?),
        "test",
    ))?;
    let id = BlobId::from_content(b"original");
    let wrong = BlobId::from_content(b"other");
    let tagged = format!(
        "{HEADER_BLOB_PREVIEW_VERSION}: v1\r\n{HEADER_BLOB_PREVIEW_SIZE}: thumbnail\r\n{HEADER_BLOB_SOURCE}: {id}\r\nETag: \"{wrong}\"\r\n"
    );
    let server = tokio::spawn(async move {
        for headers in [String::new(), String::new(), tagged] {
            let (mut socket, _) = listener.accept().await?;
            let mut buffer = [0; 4096];
            let _ = socket.read(&mut buffer).await?;
            socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: 8\r\nContent-Type: image/jpeg\r\n{headers}Connection: close\r\n\r\noriginal").as_bytes()).await?;
        }
        Ok::<_, std::io::Error>(())
    });
    assert!(!client.blobs().inspect(&id).await?.supports_previews);
    for _ in 0..2 {
        assert!(matches!(
            client
                .blobs()
                .download_preview(&id, BlobPreview::Thumbnail)
                .await,
            Err(GatewayError::Codec(_))
        ));
    }
    server.await??;
    Ok(())
}

#[tokio::test]
async fn preview_headers_and_invalid_requests_are_readable_from_an_allowed_origin() -> TestResult {
    let origin = "https://app.example.com";
    let rig = GatewayTestRig::start_with_config(gateway::ServerConfig {
        cors_allowed_origins: Some(vec![origin.to_owned()]),
        ..Default::default()
    })
    .await?;
    let http = reqwest::Client::builder().no_proxy().build()?;
    let id = BlobId::from_content(b"test");
    for (path, status) in [
        (format!("{id}/previews/small"), 404),
        ("invalid/previews/viewer".to_owned(), 400),
    ] {
        let response = http
            .get(format!("{}/v1/blobs/{path}", rig.base_url))
            .header("origin", origin)
            .bearer_auth(TOKEN_CONTROL)
            .send()
            .await?;
        assert_eq!(response.status().as_u16(), status);
        let exposed = response
            .headers()
            .get("access-control-expose-headers")
            .ok_or("missing CORS headers")?
            .to_str()?;
        for header in ["x-blob-previews", "x-blob-source", "x-blob-preview"] {
            assert!(
                exposed
                    .split(',')
                    .any(|name| name.trim().eq_ignore_ascii_case(header))
            );
        }
        let error: serde_json::Value = serde_json::from_slice(&response.bytes().await?)?;
        assert!(error.is_object());
    }
    Ok(())
}
