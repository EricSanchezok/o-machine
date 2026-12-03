// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end Control Plane tests: `/healthz`, auth/permission checks, Control RPCs, and
//! raw binary Blob upload / `HEAD` / `GET` / `ETag` `304` / RFC 9110 `Range` `206` & `416` / `413`.

use bytes::Bytes;
use gateway::{GatewayError, GatewayServerConfig};
use proto::event::BlobData;
use serde_json::json;

use crate::TestResult;
use crate::harness::{GatewayTestRig, TOKEN_CONTROL, TOKEN_DATA};

#[tokio::test]
async fn healthz_and_control_rpcs_enforce_auth_and_plane_permissions() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let admin = rig.client(TOKEN_CONTROL)?;

    // Unauthenticated liveness probe succeeds.
    let health = admin.healthz().await?;
    assert_eq!(health.status, "ok");

    // Wrong-plane token (`TOKEN_DATA`) is rejected with 403 Forbidden.
    let data_client = rig.client(TOKEN_DATA)?;
    let wrong_plane = data_client.control("status", json!({})).await;
    assert!(
        matches!(wrong_plane, Err(GatewayError::Forbidden(_))),
        "expected Forbidden, got {wrong_plane:?}"
    );

    // Unknown bearer token is rejected with 401 Unauthorized.
    let bad_client = rig.client("invalid-secret")?;
    let unauth = bad_client.control("status", json!({})).await;
    assert!(
        matches!(unauth, Err(GatewayError::Unauthorized(_))),
        "expected Unauthorized, got {unauth:?}"
    );

    // Authorized Control Plane token succeeds across RPC operations.
    let status = admin.control("status", json!({})).await?;
    assert!(status.ok);

    let set_resp = admin
        .control("state.set", json!({ "key": "app:theme", "value": "dark" }))
        .await?;
    assert!(set_resp.ok);

    let get_resp = admin
        .control("state.get", json!({ "key": "app:theme" }))
        .await?;
    assert!(get_resp.ok);
    assert_eq!(get_resp.payload["value"], json!("dark"));
    Ok(())
}

#[tokio::test]
async fn blobs_support_raw_upload_head_get_etag_304_range_206_416_and_413() -> TestResult {
    let cfg = GatewayServerConfig {
        max_blob_upload_bytes: 32 * 1024,
        ..GatewayServerConfig::default()
    };
    let rig = GatewayTestRig::start_with_config(cfg).await?;
    let admin = rig.client(TOKEN_CONTROL)?;

    // 1. Raw binary upload (16 KiB deterministic pattern, zero Base64 overhead).
    let raw: Vec<u8> = (0_u32..16_384)
        .map(|i| u8::try_from(i % 251).unwrap_or(0))
        .collect();
    let receipt = admin
        .upload_blob(BlobData::new(
            "application/octet-stream",
            Some("sample.bin".to_owned()),
            Bytes::from(raw.clone()),
        ))
        .await?;
    assert_eq!(receipt.size_bytes, 16_384);
    assert_eq!(receipt.mime, "application/octet-stream");
    assert_eq!(receipt.name.as_deref(), Some("sample.bin"));

    // 2. O(1) metadata probe via HEAD /v1/blobs/{id}.
    let meta = admin.head_blob(&receipt.id).await?;
    assert_eq!(meta.id, receipt.id);
    assert_eq!(meta.size_bytes, 16_384);
    assert_eq!(meta.name.as_deref(), Some("sample.bin"));

    // 3. Full binary download matches byte-for-byte.
    let full = admin.download_blob(&receipt.id).await?;
    assert_eq!(full.bytes.as_ref(), raw.as_slice());

    // 4. Strong ETag + immutable Cache-Control + conditional `If-None-Match` -> 304 Not Modified.
    let http = reqwest::Client::builder().no_proxy().build()?;
    let blob_url = format!("{}/v1/blobs/{}", rig.base_url, receipt.id);
    let initial = http
        .get(&blob_url)
        .header("authorization", format!("Bearer {TOKEN_CONTROL}"))
        .send()
        .await?;
    assert_eq!(initial.status().as_u16(), 200);
    let etag = initial
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .ok_or("missing ETag header")?
        .to_owned();
    let cc = initial
        .headers()
        .get("cache-control")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(cc.contains("immutable"));

    let not_modified = http
        .get(&blob_url)
        .header("authorization", format!("Bearer {TOKEN_CONTROL}"))
        .header("if-none-match", etag)
        .send()
        .await?;
    assert_eq!(not_modified.status().as_u16(), 304);
    assert!(not_modified.bytes().await?.is_empty());

    // 5. Resumable RFC 9110 `Range` download -> 206 Partial Content.
    let (slice, total) = admin.download_blob_range(&receipt.id, 100, 199).await?;
    assert_eq!(total, 16_384);
    assert_eq!(slice.as_ref(), &raw[100..=199]);

    // 6. Out-of-bounds `Range` -> 416 Range Not Satisfiable.
    let oob = admin.download_blob_range(&receipt.id, 50_000, 50_100).await;
    assert!(matches!(
        oob,
        Err(GatewayError::RangeNotSatisfiable {
            total_bytes: 16_384
        })
    ));

    // 7. Oversize upload (> 32 KiB limit) -> 413 Payload Too Large.
    let too_big = admin
        .upload_blob(BlobData::new(
            "application/octet-stream",
            None,
            Bytes::from(vec![7_u8; 40 * 1024]),
        ))
        .await;
    assert!(matches!(too_big, Err(GatewayError::PayloadTooLarge { .. })));
    Ok(())
}
