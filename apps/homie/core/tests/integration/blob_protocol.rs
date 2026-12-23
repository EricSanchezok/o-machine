// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_homie_core::HomieError;
use o_machine_homie_core::contract::{BlobPresignInput, PairMachineInput};
use proto::control::BlobDisposition;
use proto::event::BlobData;

use crate::TestResult;
use crate::harness::{HomieTestRig, wait_for_connected};

const PAYLOAD: &[u8] = b"0123456789abcdef-homie-protocol-blob";

// Exercise the local URL producer and WebView handler against real loopback gateways.
// The gateway requests stay on HTTP, so no external Iroh relay is involved.
fn iroh_endpoint() -> String {
    format!("iroh://{}", "ab".repeat(32))
}

fn request_path(url: &str) -> TestResult<&str> {
    let offset = url.find("/v1/blobs/").ok_or("missing blob path")?;
    Ok(&url[offset..])
}

async fn upload_and_presign(rig: &HomieTestRig, mime: &str) -> TestResult<sdk::BlobPresignReceipt> {
    let admin = rig.admin_client()?;
    let uploaded = admin
        .blobs()
        .upload(BlobData::new(
            mime,
            Some("sample.bin".to_owned()),
            bytes::Bytes::from_static(PAYLOAD),
        ))
        .await?;
    Ok(admin
        .blobs()
        .presign(&uploaded.id, Some(240), BlobDisposition::Inline)
        .await?)
}

#[tokio::test]
async fn fetch_protocol_blob_serves_head_full_range_and_rejects_traversal() -> TestResult {
    let rig = HomieTestRig::start().await?;
    let (_dir, runtime, _rx) = rig.pair_fresh_homie("blob-proto").await?;

    let receipt = upload_and_presign(&rig, "application/octet-stream").await?;
    let urls = runtime.session_blob_urls()?;
    let url = urls.resolve_attachment_url(&iroh_endpoint(), &receipt);
    let blob_path = request_path(&url)?;
    assert!(!url.contains("ticket="));
    assert_ne!(url, urls.resolve_attachment_url(&iroh_endpoint(), &receipt));

    // A bare digest, an unknown handle, and a valid handle for the wrong digest are denied.
    let bare = format!("/v1/blobs/{}", receipt.id);
    let wrong = blob_path.replace(receipt.id.as_str(), &format!("sha256:{}", "0".repeat(64)));
    for denied in [format!("{bare}?handle=unknown"), wrong, bare] {
        let error = runtime.fetch_protocol_blob("HEAD", &denied, None).await;
        assert_eq!(error.status, 403);
        assert!(error.body.is_empty());
    }
    // HEAD returns metadata without body bytes.
    let head = runtime.fetch_protocol_blob("HEAD", blob_path, None).await;
    assert_eq!(head.status, 200);
    assert_eq!(head.content_type, "application/octet-stream");
    assert_eq!(head.content_length, Some(PAYLOAD.len() as u64));
    assert!(head.accept_ranges);
    assert!(head.body.is_empty());

    // Full GET returns 200 OK with exact bytes.
    let full = runtime.fetch_protocol_blob("GET", blob_path, None).await;
    assert_eq!(full.status, 200);
    assert_eq!(full.body, PAYLOAD);

    // Range GET returns 206 Partial Content with RFC 9110 Content-Range.
    let partial = runtime
        .fetch_protocol_blob("GET", blob_path, Some("bytes=10-15"))
        .await;
    assert_eq!(partial.status, 206);
    assert_eq!(partial.body, &PAYLOAD[10..=15]);
    assert_eq!(
        partial.content_range.as_deref(),
        Some(format!("bytes 10-15/{}", PAYLOAD.len()).as_str())
    );

    // Unsatisfiable range returns 416.
    let oob = runtime
        .fetch_protocol_blob("GET", blob_path, Some("bytes=999-1024"))
        .await;
    assert_eq!(oob.status, 416);
    assert_eq!(
        oob.content_range.as_deref(),
        Some(format!("bytes */{}", PAYLOAD.len()).as_str())
    );

    // Traversal and non-GET/HEAD methods are strictly rejected.
    let bad_path = runtime
        .fetch_protocol_blob("GET", "/v1/blobs/../etc/passwd", None)
        .await;
    assert_eq!(bad_path.status, 400);
    let bad_method = runtime.fetch_protocol_blob("POST", blob_path, None).await;
    assert_eq!(bad_method.status, 405);

    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn local_media_retries_and_requests_cannot_follow_a_switch_or_reconnect() -> TestResult {
    let a = HomieTestRig::start().await?;
    let b = HomieTestRig::start().await?;
    let receipt_a = upload_and_presign(&a, "text/plain").await?;
    let receipt_b = upload_and_presign(&b, "application/octet-stream").await?;
    assert_eq!(receipt_a.id, receipt_b.id);
    let (_dir, runtime, mut rx) = a.pair_fresh_homie("a").await?;
    let resolver_a = runtime.session_blob_urls()?;
    let url_a = resolver_a.resolve_attachment_url(&iroh_endpoint(), &receipt_a);
    let path_a = request_path(&url_a)?;
    let head_a = runtime.fetch_protocol_blob("HEAD", path_a, None).await;
    assert_eq!(head_a.status, 200);
    assert_eq!(head_a.content_type.split(';').next(), Some("text/plain"));

    // Expiry prevents serving the URL. A retry must still match both the blob and session.
    let mut expired_receipt = receipt_a.clone();
    expired_receipt.expires_at_ms = 0;
    let expired = resolver_a.resolve_attachment_url(&iroh_endpoint(), &expired_receipt);
    let denied = runtime
        .fetch_protocol_blob("GET", request_path(&expired)?, None)
        .await;
    assert_eq!(denied.status, 403);
    let (_, handle) = expired.split_once("?handle=").ok_or("missing handle")?;
    let mut retry = BlobPresignInput {
        session: None,
        blob_id: format!("sha256:{}", "0".repeat(64)),
        force_refresh: true,
        previous_local_handle: Some(handle.to_owned()),
    };
    assert!(matches!(
        runtime.presign_blob(&retry).await,
        Err(HomieError::InvalidArgument(_))
    ));
    retry.blob_id = receipt_a.id.to_string();
    let refreshed = runtime.presign_blob(&retry).await?;
    assert!(refreshed.presigned_url.starts_with(&a.base_url));

    runtime
        .pair_machine(&PairMachineInput {
            pairing_uri: b.mint_pairing_uri().await?,
            machine_name: Some("b".to_owned()),
            label: None,
            device_label: None,
            allow_insecure_http: false,
        })
        .await?;
    wait_for_connected(&runtime, &mut rx).await?;
    let url_b = runtime
        .session_blob_urls()?
        .resolve_attachment_url(&iroh_endpoint(), &receipt_b);
    let head_b = runtime
        .fetch_protocol_blob("HEAD", request_path(&url_b)?, None)
        .await;
    assert_eq!(head_b.status, 200);
    assert_eq!(head_b.content_type, "application/octet-stream");
    // Late issuance using a captured resolver must never register in B.
    let late = resolver_a.resolve_attachment_url(&iroh_endpoint(), &receipt_a);
    for old_path in [path_a, request_path(&late)?] {
        assert_eq!(
            runtime
                .fetch_protocol_blob("HEAD", old_path, None)
                .await
                .status,
            403
        );
    }
    // Seed B's cache for the same digest. A retry from A cannot even hit this cache.
    retry.force_refresh = false;
    let fresh_b = runtime
        .presign_blob(&BlobPresignInput {
            session: None,
            previous_local_handle: None,
            ..retry.clone()
        })
        .await?;
    assert!(fresh_b.presigned_url.starts_with(&b.base_url));
    assert!(matches!(
        runtime.presign_blob(&retry).await,
        Err(HomieError::InvalidArgument(_))
    ));

    runtime.select_machine("a").await?;
    wait_for_connected(&runtime, &mut rx).await?;
    assert_eq!(
        runtime
            .fetch_protocol_blob("HEAD", path_a, None)
            .await
            .status,
        403
    );
    assert!(matches!(
        runtime.presign_blob(&retry).await,
        Err(HomieError::InvalidArgument(_))
    ));
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn explicit_reconnect_invalidates_local_media_even_on_the_same_machine() -> TestResult {
    let rig = HomieTestRig::start().await?;
    let receipt = upload_and_presign(&rig, "application/octet-stream").await?;
    let (_dir, runtime, mut rx) = rig.pair_fresh_homie("studio").await?;
    let url = runtime
        .session_blob_urls()?
        .resolve_attachment_url(&iroh_endpoint(), &receipt);
    let path = request_path(&url)?;
    assert_eq!(
        runtime.fetch_protocol_blob("HEAD", path, None).await.status,
        200
    );
    runtime.reconnect_machine()?;
    wait_for_connected(&runtime, &mut rx).await?;
    assert_eq!(
        runtime.fetch_protocol_blob("HEAD", path, None).await.status,
        403
    );
    runtime.shutdown().await;
    assert_eq!(
        runtime.fetch_protocol_blob("HEAD", path, None).await.status,
        503
    );
    Ok(())
}

#[tokio::test]
async fn preview_churn_cannot_evict_an_original_or_prevent_its_renewal() -> TestResult {
    use o_machine_homie_core::contract::{AttachmentQuery, BlobPreviewInput, PreviewSize};
    let rig = HomieTestRig::start().await?;
    let receipt = upload_and_presign(&rig, "application/octet-stream").await?;
    let (_dir, runtime, _rx) = rig.pair_fresh_homie("catalog").await?;
    let session = runtime
        .chat_attachments(&AttachmentQuery::default())
        .await?
        .session;
    let original = runtime
        .session_blob_urls()?
        .resolve_attachment_url(&iroh_endpoint(), &receipt);
    let mut first = String::new();
    for i in 0_u32..2_100 {
        let url = runtime.blob_preview_url(&BlobPreviewInput {
            session: session.clone(),
            blob_id: proto::BlobId::from_content(&i.to_be_bytes()).to_string(),
            size: PreviewSize::Thumbnail,
        })?;
        if i == 0 {
            first = url;
        }
    }
    assert_eq!(
        runtime
            .fetch_protocol_blob("HEAD", request_path(&first)?, None)
            .await
            .status,
        403
    );
    assert_eq!(
        runtime
            .fetch_protocol_blob("GET", request_path(&original)?, None)
            .await
            .body,
        PAYLOAD
    );
    let (_, handle) = original
        .split_once("?handle=")
        .ok_or("missing original handle")?;
    runtime
        .presign_blob(&BlobPresignInput {
            session: None,
            blob_id: receipt.id.to_string(),
            force_refresh: true,
            previous_local_handle: Some(handle.into()),
        })
        .await?;
    runtime.shutdown().await;
    Ok(())
}
