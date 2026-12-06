// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end Control Plane tests: `/healthz`, auth/permission checks, Control RPCs, and
//! raw binary Blob upload / `HEAD` / `GET` / `ETag` `304` / RFC 9110 `Range` `206` & `416` / `413`.

use bytes::Bytes;
use gateway::{GatewayError, ServerConfig};
use proto::event::BlobData;
use serde_json::json;

use crate::TestResult;
use crate::harness::{GatewayTestRig, TOKEN_CONTROL, TOKEN_DATA, TOKEN_EXTENSION};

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
    let cfg = ServerConfig {
        max_blob_upload_bytes: 32 * 1024,
        ..ServerConfig::default()
    };
    let rig = GatewayTestRig::start_with_config(cfg).await?;
    let admin = rig.client(TOKEN_CONTROL)?;

    // 1. Raw binary upload (16 KiB deterministic pattern, zero Base64 overhead).
    let raw: Vec<u8> = (0_u32..16_384)
        .map(|i| u8::try_from(i % 251).unwrap_or(0))
        .collect();
    let receipt = admin
        .blobs()
        .upload(BlobData::new(
            "application/octet-stream",
            Some("sample.bin".to_owned()),
            Bytes::from(raw.clone()),
        ))
        .await?;
    assert_eq!(receipt.size_bytes, 16_384);
    assert_eq!(receipt.mime, "application/octet-stream");
    assert_eq!(receipt.name.as_deref(), Some("sample.bin"));

    // 2. O(1) metadata probe via HEAD /v1/blobs/{id}.
    let meta = admin.blobs().head(&receipt.id).await?;
    assert_eq!(meta.id, receipt.id);
    assert_eq!(meta.size_bytes, 16_384);
    assert_eq!(meta.name.as_deref(), Some("sample.bin"));

    // 3. Full binary download matches byte-for-byte.
    let full = admin.blobs().download(&receipt.id).await?;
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
    let (slice, total) = admin.blobs().download_range(&receipt.id, 100, 199).await?;
    assert_eq!(total, 16_384);
    assert_eq!(slice.as_ref(), &raw[100..=199]);

    // 6. Out-of-bounds `Range` -> 416 Range Not Satisfiable.
    let oob = admin
        .blobs()
        .download_range(&receipt.id, 50_000, 50_100)
        .await;
    assert!(matches!(
        oob,
        Err(GatewayError::RangeNotSatisfiable {
            total_bytes: 16_384
        })
    ));

    // 7. Oversize upload (> 32 KiB limit) -> 413 Payload Too Large.
    let too_big = admin
        .blobs()
        .upload(BlobData::new(
            "application/octet-stream",
            None,
            Bytes::from(vec![7_u8; 40 * 1024]),
        ))
        .await;
    assert!(matches!(too_big, Err(GatewayError::PayloadTooLarge { .. })));
    Ok(())
}

#[tokio::test]
async fn typed_control_sdk_round_trips_status_config_slots_tokens_bots_usage_and_blobs()
-> TestResult {
    use proto::identity::FieldPatch;
    use proto::runtime::RuntimeConfigPatch;
    use proto::store::BotQuery;

    let rig = GatewayTestRig::start().await?;
    let admin = rig.client(TOKEN_CONTROL)?;

    let status = admin.status().await?;
    assert!(!status.models.is_empty(), "expected non-empty models list");

    let models = admin.runtime().models().await?;
    assert_eq!(models, status.models);

    let caps = admin.runtime().capabilities().await?;
    assert_eq!(caps.capabilities, status.capabilities);

    let cfg = admin.config().get().await?;
    let patched = admin
        .config()
        .patch(&RuntimeConfigPatch {
            bot_model: FieldPatch::Set(cfg.default_model.clone()),
            ..RuntimeConfigPatch::default()
        })
        .await?;
    assert_eq!(
        patched.bot_model.as_deref(),
        Some(cfg.default_model.as_str())
    );

    assert_eq!(
        admin
            .slots()
            .put("persona", "Be crisp and helpful.")
            .await?,
        1
    );
    let slots = admin.slots().list().await?;
    assert_eq!(slots.len(), 1);
    assert_eq!(slots[0].slot_id, "persona");
    assert!(admin.slots().delete("persona").await?);
    let remaining_slots = admin.slots().list().await?;
    assert!(
        remaining_slots.is_empty(),
        "expected slots empty after delete: {remaining_slots:?}"
    );

    let roster = admin.bots().roster().await?;
    assert!(roster.is_empty(), "expected empty roster: {roster:?}");
    let page = admin.bots().query(&BotQuery::default()).await?;
    assert!(
        page.items.is_empty(),
        "expected empty bot query: {:?}",
        page.items
    );

    let tokens = admin.tokens().list().await?;
    assert!(!tokens.is_empty(), "expected at least one auth token");
    assert!(!admin.tokens().revoke("nonexistent-token-id").await?);

    let summary = admin.telemetry().usage_summary(None, None, None).await?;
    assert_eq!(summary.calls, 0);
    let usage_rows = admin
        .telemetry()
        .usage_list(None, None, None, Some(10))
        .await?;
    assert!(
        usage_rows.is_empty(),
        "expected no usage rows yet: {usage_rows:?}"
    );

    let events = admin
        .timeline()
        .events_since("foreground", 0, Some(20))
        .await?;
    assert!(
        events.events.is_empty(),
        "expected empty foreground timeline: {:?}",
        events.events
    );
    assert!(!events.has_more);

    let sweep = admin.blobs().sweep(Some(0)).await?;
    assert_eq!(sweep.removed, 0);
    Ok(())
}

#[tokio::test]
async fn unauthenticated_endpoints_reject_before_body_and_multi_chunk_blob_streams_cleanly()
-> TestResult {
    let rig = GatewayTestRig::start_with_config(ServerConfig {
        max_blob_upload_bytes: 1024 * 1024,
        ..ServerConfig::default()
    })
    .await?;

    // 1. Unauthenticated POST /v1/blobs and POST /v1/control must fail 401 BEFORE body/size checks.
    let http = reqwest::Client::builder().no_proxy().build()?;
    let oversized_unauth = http
        .post(format!("{}/v1/blobs", rig.base_url))
        .header("content-type", "application/octet-stream")
        .body(vec![b'z'; 2 * 1024 * 1024])
        .send()
        .await?;
    assert_eq!(
        oversized_unauth.status().as_u16(),
        401,
        "unauthenticated blob upload must reject 401 before checking/reading body"
    );

    let unauth_ctrl = http
        .post(format!("{}/v1/control", rig.base_url))
        .header("content-type", "application/json")
        .body(r#"{"method":"status","params":{}}"#)
        .send()
        .await?;
    assert_eq!(unauth_ctrl.status().as_u16(), 401);

    // 2. Multi-chunk (>512 KiB) streaming download serves exact full payload + Range 206 + ETag 304.
    let client = rig.client(TOKEN_DATA)?;
    let payload: Vec<u8> = (0..(600 * 1024))
        .map(|i| u8::try_from(i % 251).unwrap_or(0))
        .collect();
    let receipt = client
        .blobs()
        .upload(BlobData::new(
            "application/octet-stream",
            Some("chunked.bin".to_owned()),
            Bytes::from(payload.clone()),
        ))
        .await?;
    let full = client.blobs().download(&receipt.id).await?;
    assert_eq!(full.bytes.as_ref(), payload.as_slice());

    let (slice_bytes, total_size) = client
        .blobs()
        .download_range(&receipt.id, 260_000, 300_000)
        .await?;
    assert_eq!(total_size, u64::try_from(payload.len())?);
    assert_eq!(slice_bytes.as_ref(), &payload[260_000..=300_000]);

    let not_modified = http
        .get(format!("{}/v1/blobs/{}", rig.base_url, receipt.id))
        .bearer_auth(TOKEN_DATA)
        .header("if-none-match", format!("\"{}\"", receipt.id))
        .send()
        .await?;
    assert_eq!(not_modified.status().as_u16(), 304);
    Ok(())
}

fn sample_skill_file(
    path: &str,
    mime: &str,
    bytes: &'static [u8],
    executable: bool,
) -> gateway::LocalSkillFile {
    gateway::LocalSkillFile {
        path: path.to_owned(),
        mime: mime.to_owned(),
        bytes: Bytes::from_static(bytes),
        executable,
    }
}

#[tokio::test]
async fn skills_api_round_trips_put_tree_incremental_diff_etag_and_delete() -> TestResult {
    use gateway::CancelToken;

    let rig = GatewayTestRig::start().await?;
    let admin = rig.client(TOKEN_CONTROL)?;
    let cancel = CancelToken::new();

    let empty = admin.skills().list(None).await?;
    assert!(!empty.unchanged);
    assert!(
        empty.skills.is_empty(),
        "expected empty skills list: {:?}",
        empty.skills
    );

    let render_sh = sample_skill_file(
        "scripts/render.sh",
        "text/x-shellscript; charset=utf-8",
        b"#!/bin/sh\necho ok\n",
        true,
    );
    let spec_md = sample_skill_file(
        "references/spec.md",
        "text/markdown; charset=utf-8",
        b"# Spec\n",
        false,
    );

    let first = admin
        .skills()
        .put_tree(
            "pdf-editor",
            "Edit PDFs safely",
            vec![
                sample_skill_file(
                    "SKILL.md",
                    "text/markdown; charset=utf-8",
                    b"# PDF Editor v1\n",
                    false,
                ),
                render_sh.clone(),
                spec_md.clone(),
            ],
            &cancel,
        )
        .await?;
    assert_eq!(first.uploaded_files, 3);
    assert_eq!(first.reused_files, 0);
    assert_eq!(first.skill.files.len(), 3);
    assert!(
        first
            .skill
            .files
            .iter()
            .any(|f| f.path == "scripts/render.sh" && f.executable)
    );

    let listed = admin.skills().list(None).await?;
    assert!(!listed.unchanged && listed.skills.len() == 1 && listed.skills[0].name == "pdf-editor");

    let hit = admin.skills().list(Some(&listed.root_sha256)).await?;
    assert!(hit.unchanged);
    assert!(
        hit.skills.is_empty(),
        "expected empty skills on unchanged ETag hit: {:?}",
        hit.skills
    );

    // Modify only SKILL.md -> incremental diff reuses 2 unchanged blobs and uploads only 1.
    let updated = admin
        .skills()
        .put_tree(
            "pdf-editor",
            "Edit PDFs safely v2",
            vec![
                sample_skill_file(
                    "SKILL.md",
                    "text/markdown; charset=utf-8",
                    b"# PDF Editor v2\n",
                    false,
                ),
                render_sh,
                spec_md,
            ],
            &cancel,
        )
        .await?;
    assert_eq!(updated.uploaded_files, 1);
    assert_eq!(updated.reused_files, 2);
    assert_ne!(updated.skill.tree_sha256, first.skill.tree_sha256);

    let fetched = admin
        .skills()
        .get("pdf-editor")
        .await?
        .ok_or("expected pdf-editor record")?;
    assert_eq!(fetched.description, "Edit PDFs safely v2");
    assert_eq!(fetched.tree_sha256, updated.skill.tree_sha256);

    // Remote `PlaneAccess::EXTENSION_ONLY` node can read skill metadata over live HTTP,
    // while write operations (`skill.put` / `skill.delete`) are strictly rejected.
    assert_remote_extension_only_readonly_skills(&rig, &updated.skill.tree_sha256).await?;

    assert!(admin.skills().delete("pdf-editor").await?);
    assert!(!admin.skills().delete("pdf-editor").await?);
    assert!(admin.skills().get("pdf-editor").await?.is_none());
    Ok(())
}

async fn assert_remote_extension_only_readonly_skills(
    rig: &GatewayTestRig,
    expected_tree_sha256: &str,
) -> TestResult {
    let remote = rig.client(TOKEN_EXTENSION)?;
    let remote_list = remote.skills().list(None).await?;
    assert_eq!(remote_list.skills.len(), 1);
    assert_eq!(remote_list.skills[0].name, "pdf-editor");
    let remote_get = remote
        .skills()
        .get("pdf-editor")
        .await?
        .ok_or("expected remote skill.get")?;
    assert_eq!(remote_get.tree_sha256, expected_tree_sha256);
    assert!(matches!(
        remote.skills().delete("pdf-editor").await,
        Err(GatewayError::Unauthorized(_))
    ));
    assert!(matches!(
        remote
            .skills()
            .put(&proto::skill::SkillPutRequest {
                name: "hijack".to_owned(),
                description: "denied".to_owned(),
                files: Vec::new(),
                content: Some("# denied".to_owned()),
            })
            .await,
        Err(GatewayError::Unauthorized(_))
    ));
    Ok(())
}
