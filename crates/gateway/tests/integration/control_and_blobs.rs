// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end Control Plane tests: `/healthz`, auth/permission checks, Control RPCs, and
//! raw binary Blob upload / `HEAD` / `GET` / `ETag` `304` / RFC 9110 `Range` `206` & `416` / `413`.

use bytes::Bytes;
use gateway::{
    CreateTokenRequest, GatewayError, RateLimitConfig, RotateTokenRequest, ServerConfig,
    parse_ip_net,
};
use proto::event::BlobData;
use proto::{PlaneAccess, SourceId};
use serde_json::json;

use crate::TestResult;
use crate::harness::{GatewayTestRig, TOKEN_CONTROL, TOKEN_DATA, TOKEN_EXTENSION};

#[tokio::test]
async fn healthz_and_control_rpcs_enforce_auth_and_plane_permissions() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let admin = rig.client(TOKEN_CONTROL)?;

    // Unauthenticated liveness probe succeeds and leaks ONLY `status` + `machine_id`.
    let health = admin.healthz().await?;
    assert_eq!(health.status, "ok");
    let http = reqwest::Client::builder().no_proxy().build()?;
    let raw_bytes = http
        .get(format!("{}/healthz", rig.base_url))
        .send()
        .await?
        .bytes()
        .await?;
    let raw_health: serde_json::Value = serde_json::from_slice(&raw_bytes)?;
    let health_obj = raw_health
        .as_object()
        .ok_or("expected JSON object from /healthz")?;
    assert_eq!(health_obj.get("status"), Some(&json!("ok")));
    assert!(health_obj.contains_key("machine_id"));
    assert_eq!(
        health_obj.len(),
        2,
        "unauthenticated /healthz must expose only status and machine_id: {raw_health}"
    );

    // Authenticated status snapshot carries server platform target.
    let typed_status = admin.status().await?;
    assert_eq!(
        typed_status.platform.as_deref(),
        Some(proto::current_platform_target().as_str())
    );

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
    assert_eq!(cc, "private, max-age=31536000, immutable");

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

    let model_snapshot = admin.runtime().models().await?;
    assert_eq!(model_snapshot.models, status.models);
    assert_eq!(model_snapshot.route_aliases, status.route_aliases);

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
async fn unauthenticated_blob_upload_is_rejected_before_receiving_the_body() -> TestResult {
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

    let max_bytes = 1024 * 1024;
    let rig = GatewayTestRig::start_with_config(ServerConfig {
        max_blob_upload_bytes: max_bytes,
        ..ServerConfig::default()
    })
    .await?;

    // Send only the headers. Writing the body races an early 401 against a TCP reset
    // and cannot prove that the server rejected the request before reading it.
    let mut socket = tokio::net::TcpStream::connect(rig.addr).await?;
    let headers = format!(
        "POST /v1/blobs HTTP/1.1\r\nHost: {}\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        rig.addr,
        max_bytes * 2,
    );
    socket.write_all(headers.as_bytes()).await?;
    let mut status = String::new();
    crate::harness::timeout_op(
        "401 response before sending the oversized upload",
        BufReader::new(socket).read_line(&mut status),
    )
    .await??;
    assert_eq!(status.split_whitespace().nth(1), Some("401"));
    Ok(())
}

#[tokio::test]
async fn multi_chunk_blob_download_preserves_the_full_payload_and_byte_range() -> TestResult {
    let rig = GatewayTestRig::start_with_config(ServerConfig {
        max_blob_upload_bytes: 1024 * 1024,
        ..ServerConfig::default()
    })
    .await?;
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

    // Scoped remote extension without `SyscallScope::Skills` can read skill metadata over live HTTP,
    // while write operations (`skill.put` / `skill.delete`) are strictly rejected.
    assert_remote_extension_readonly_skills(&rig, &updated.skill.tree_sha256).await?;

    assert!(admin.skills().delete("pdf-editor").await?);
    assert!(!admin.skills().delete("pdf-editor").await?);
    assert!(admin.skills().get("pdf-editor").await?.is_none());
    Ok(())
}

async fn assert_remote_extension_readonly_skills(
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
                requires: Vec::new(),
            })
            .await,
        Err(GatewayError::Unauthorized(_))
    ));
    Ok(())
}

#[tokio::test]
async fn rate_limiting_and_trusted_proxies_enforce_429_and_block_spoofing() -> TestResult {
    let http = reqwest::Client::builder().no_proxy().build()?;

    // 1. Default `trusted_proxies = []`: X-Forwarded-For spoofing is ignored completely.
    let rig = GatewayTestRig::start_with_config(ServerConfig {
        rate_limit: RateLimitConfig {
            enabled: true,
            identity_per_min: 3,
            pair_redeem_per_min: 2,
            auth_failures_per_min: 2,
            ..RateLimitConfig::default()
        },
        ..ServerConfig::default()
    })
    .await?;

    for idx in 0..3 {
        let resp = http
            .get(format!("{}/v1/identity", rig.base_url))
            .header("x-forwarded-for", format!("198.51.100.{idx}"))
            .send()
            .await?;
        assert_eq!(resp.status().as_u16(), 200);
    }
    let id_limited = http
        .get(format!("{}/v1/identity", rig.base_url))
        .header("x-forwarded-for", "198.51.100.99")
        .send()
        .await?;
    assert_eq!(id_limited.status().as_u16(), 429);
    let retry_after: u64 = id_limited
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .ok_or("missing Retry-After header on 429")?
        .parse()?;
    assert!(retry_after >= 1);

    // Pair redeem bucket (2/min): 2 failures return 401, 3rd returns 429.
    let bad_redeem_body = serde_json::to_vec(&json!({
        "code": "invalid-ticket",
        "client_nonce": "nonce-test-1"
    }))?;
    for _ in 0..2 {
        let resp = http
            .post(format!("{}/v1/pair/redeem", rig.base_url))
            .header("content-type", "application/json")
            .body(bad_redeem_body.clone())
            .send()
            .await?;
        assert_eq!(resp.status().as_u16(), 401);
    }
    let redeem_limited = http
        .post(format!("{}/v1/pair/redeem", rig.base_url))
        .header("content-type", "application/json")
        .body(bad_redeem_body)
        .send()
        .await?;
    assert_eq!(redeem_limited.status().as_u16(), 429);
    assert!(redeem_limited.headers().contains_key("retry-after"));

    // Valid authenticated traffic never consumes auth-failure budget.
    let admin = rig.client(TOKEN_CONTROL)?;
    for _ in 0..5 {
        let _ = admin.status().await?;
    }

    // Two 401 Unauthorized failures exhaust auth_failures_per_min=2 -> 3rd attempt sheds with 429!
    let bad = rig.client("wrong-bearer-secret")?;
    for _ in 0..2 {
        assert!(matches!(
            bad.status().await,
            Err(GatewayError::Unauthorized(_))
        ));
    }
    let shed = bad.status().await;
    assert!(
        matches!(
            shed,
            Err(GatewayError::RateLimited {
                retry_after_secs: Some(s),
                ..
            }) if s >= 1
        ),
        "expected RateLimited on 3rd auth failure, got {shed:?}"
    );
    Ok(())
}

#[tokio::test]
async fn trusted_proxies_isolate_clients_by_rightmost_untrusted_xff_hop() -> TestResult {
    let http = reqwest::Client::builder().no_proxy().build()?;
    let proxied = GatewayTestRig::start_with_config(ServerConfig {
        trusted_proxies: vec![parse_ip_net("127.0.0.1/32")?],
        rate_limit: RateLimitConfig {
            enabled: true,
            identity_per_min: 2,
            pair_redeem_per_min: 10,
            auth_failures_per_min: 20,
            ..RateLimitConfig::default()
        },
        ..ServerConfig::default()
    })
    .await?;

    for spoof in ["1.1.1.1", "2.2.2.2"] {
        let resp = http
            .get(format!("{}/v1/identity", proxied.base_url))
            .header("x-forwarded-for", format!("{spoof}, 198.51.100.10"))
            .send()
            .await?;
        assert_eq!(resp.status().as_u16(), 200);
    }
    // Same right-most client IP (`198.51.100.10`) with another spoofed left-hand IP still hits 429!
    let blocked_a = http
        .get(format!("{}/v1/identity", proxied.base_url))
        .header("x-forwarded-for", "9.9.9.9, 198.51.100.10")
        .send()
        .await?;
    assert_eq!(blocked_a.status().as_u16(), 429);

    // Independent client IP (`198.51.100.20`) behind the same reverse proxy is unaffected.
    let allowed_b = http
        .get(format!("{}/v1/identity", proxied.base_url))
        .header("x-forwarded-for", "198.51.100.20")
        .send()
        .await?;
    assert_eq!(allowed_b.status().as_u16(), 200);
    Ok(())
}

#[tokio::test]
async fn tokens_api_create_and_rotate_work_over_http() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let admin = rig.client(TOKEN_CONTROL)?;

    let created = admin
        .tokens()
        .create(&CreateTokenRequest {
            source_id: SourceId::new("cli:ci-bot")?,
            planes: PlaneAccess::CONTROL_ONLY,
            label: Some("CI Deployer".to_owned()),
            ttl_secs: Some(3600),
            extension: None,
        })
        .await?;
    assert!(created.summary.created_at.is_some());
    assert!(created.summary.expires_at.is_some());
    assert_eq!(created.summary.policy.label.as_deref(), Some("CI Deployer"));

    // Newly minted token authenticates cleanly and updates `last_used_at`.
    let minted_client = rig.client(&created.token)?;
    let _ = minted_client.status().await?;

    let summaries = admin.tokens().list().await?;
    let entry = summaries
        .iter()
        .find(|t| t.id == created.summary.id)
        .ok_or("created token missing from token.list")?;
    assert_eq!(entry.created_at, created.summary.created_at);
    assert_eq!(entry.expires_at, created.summary.expires_at);
    assert!(entry.last_used_at.is_some());

    // Self-rotation with default immediate revocation (`grace_secs: None` -> 0).
    let rotated = minted_client
        .tokens()
        .rotate(&RotateTokenRequest {
            id: None,
            ttl_secs: None,
            grace_secs: None,
        })
        .await?;
    assert_eq!(rotated.previous_id, created.summary.id);
    assert_eq!(rotated.previous_expires_at, None);
    assert!(matches!(
        minted_client.status().await,
        Err(GatewayError::Unauthorized(_))
    ));
    let rotated_client = rig.client(&rotated.token)?;
    let _ = rotated_client.status().await?;

    // Admin rotation with grace window keeps previous token temporarily valid.
    let grace_rotated = admin
        .tokens()
        .rotate(&RotateTokenRequest {
            id: Some(rotated.summary.id.clone()),
            ttl_secs: Some(7200),
            grace_secs: Some(60),
        })
        .await?;
    assert!(grace_rotated.previous_expires_at.is_some());
    let _ = rotated_client.status().await?;
    let newest_client = rig.client(&grace_rotated.token)?;
    let _ = newest_client.status().await?;
    Ok(())
}

#[tokio::test]
async fn security_headers_probes_and_blob_403_and_ws_cap_are_enforced() -> TestResult {
    let rig = GatewayTestRig::start_with_config(ServerConfig {
        max_ws_connections: 1,
        cors_allowed_origins: Some(vec!["https://app.example.com".to_owned()]),
        ..ServerConfig::default()
    })
    .await?;
    let http = reqwest::Client::builder().no_proxy().build()?;
    let hdr = |r: &reqwest::Response, name: &str| {
        r.headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };

    // 1. /livez & /readyz return 200 with Cache-Control: no-store while healthy.
    let live = http.get(format!("{}/livez", rig.base_url)).send().await?;
    assert_eq!(live.status().as_u16(), 200);
    assert_eq!(hdr(&live, "cache-control").as_deref(), Some("no-store"));
    let ready = http.get(format!("{}/readyz", rig.base_url)).send().await?;
    assert_eq!(ready.status().as_u16(), 200);

    // 2. 401 responses carry WWW-Authenticate: Bearer + Cache-Control: no-store.
    let unauth = http
        .post(format!("{}/v1/control", rig.base_url))
        .header("content-type", "application/json")
        .body(r#"{"op":"status","payload":{}}"#)
        .send()
        .await?;
    assert_eq!(unauth.status().as_u16(), 401);
    assert_eq!(hdr(&unauth, "www-authenticate").as_deref(), Some("Bearer"));
    assert_eq!(hdr(&unauth, "cache-control").as_deref(), Some("no-store"));

    // 3. Extension token without Storage scope gets 403 Forbidden (not 401) on blob upload.
    let no_storage_perms = proto::ExtensionPermissions::minimal(proto::ExtensionId::new("nostor")?);
    rig.kernel.gateway().set_memory_token(
        "tok-nostor",
        kernel::gateway::TokenPolicy::extension(no_storage_perms),
    )?;
    let forbidden_up = http
        .post(format!("{}/v1/blobs", rig.base_url))
        .header("authorization", "Bearer tok-nostor")
        .body("hello")
        .send()
        .await?;
    assert_eq!(forbidden_up.status().as_u16(), 403);

    // 4. Blob download sets Vary: Authorization, X-Content-Type-Options: nosniff, and sandbox CSP.
    let admin = rig.client(TOKEN_CONTROL)?;
    let receipt = admin
        .blobs()
        .upload(proto::event::BlobData::new(
            "text/html",
            Some("note.html".to_owned()),
            bytes::Bytes::from_static(b"<script>alert(1)</script>"),
        ))
        .await?;
    let dl = http
        .get(format!("{}/v1/blobs/{}", rig.base_url, receipt.id))
        .header("authorization", format!("Bearer {TOKEN_CONTROL}"))
        .send()
        .await?;
    assert_eq!(dl.status().as_u16(), 200);
    assert_eq!(hdr(&dl, "vary").as_deref(), Some("Authorization"));
    assert_eq!(
        hdr(&dl, "x-content-type-options").as_deref(),
        Some("nosniff")
    );
    assert_eq!(
        hdr(&dl, "content-security-policy").as_deref(),
        Some("default-src 'none'; sandbox")
    );

    // 5. CORS preflight explicitly allows Authorization header (WHATWG Fetch compliant).
    let preflight = http
        .request(
            reqwest::Method::OPTIONS,
            format!("{}/v1/control", rig.base_url),
        )
        .header("origin", "https://app.example.com")
        .header("access-control-request-method", "POST")
        .header(
            "access-control-request-headers",
            "authorization, content-type",
        )
        .send()
        .await?;
    let allow_hdrs = hdr(&preflight, "access-control-allow-headers")
        .unwrap_or_default()
        .to_ascii_lowercase();
    assert!(allow_hdrs.contains("authorization"), "got '{allow_hdrs}'");

    // 6. max_ws_connections = 1 sheds 2nd concurrent WS with 429 + Retry-After.
    let conn1 = rig.client(TOKEN_DATA)?.connect_data("cli").await?;
    let Err(conn2_err) = admin
        .connect_signals(proto::signal::SignalFilter::default())
        .await
    else {
        return Err("expected 2nd concurrent WS to fail with 429".into());
    };
    assert!(matches!(
        conn2_err,
        GatewayError::RateLimited {
            retry_after_secs: Some(s),
            ..
        } if s >= 1
    ));
    conn1.close().await;
    Ok(())
}

#[tokio::test]
async fn streaming_blob_upload_handles_chunked_bodies_and_rejects_oversize_midstream() -> TestResult
{
    let cfg = ServerConfig {
        max_blob_upload_bytes: 16 * 1024,
        ..ServerConfig::default()
    };
    let rig = GatewayTestRig::start_with_config(cfg).await?;
    let addr = rig
        .base_url
        .strip_prefix("http://")
        .ok_or("expected http:// base_url")?;

    // 1. Chunked transfer-encoded multi-chunk stream (no Content-Length header) succeeds.
    let chunks: Vec<Vec<u8>> = (0_u8..4)
        .map(|idx| vec![idx.wrapping_add(1); 3 * 1024])
        .collect();
    let expected: Vec<u8> = chunks.iter().flatten().copied().collect();
    let (status, body) = send_chunked_post(addr, "/v1/blobs?name=chunked.bin", &chunks).await?;
    assert_eq!(status, 201);
    let receipt: serde_json::Value = serde_json::from_slice(&body)?;
    assert_eq!(receipt["size_bytes"], json!(12 * 1024));
    let id = proto::BlobId::new(
        receipt["id"]
            .as_str()
            .ok_or("missing receipt id in streaming blob response")?,
    )?;
    let downloaded = rig.client(TOKEN_CONTROL)?.blobs().download(&id).await?;
    assert_eq!(downloaded.bytes.as_ref(), expected.as_slice());

    // 2. Chunked stream with no Content-Length exceeding max_blob_upload_bytes aborts with 413.
    let oversize_chunks: Vec<Vec<u8>> = (0_u8..6).map(|_| vec![0xAA; 4 * 1024]).collect();
    let (oversize_status, _) = send_chunked_post(addr, "/v1/blobs", &oversize_chunks).await?;
    assert_eq!(oversize_status, 413);
    Ok(())
}

async fn send_chunked_post(
    addr: &str,
    path: &str,
    chunks: &[Vec<u8>],
) -> Result<(u16, Vec<u8>), Box<dyn std::error::Error>> {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let mut stream = tokio::net::TcpStream::connect(addr).await?;
    let head = format!(
        "POST {path} HTTP/1.1\r\n\
         Host: {addr}\r\n\
         Authorization: Bearer {TOKEN_CONTROL}\r\n\
         Content-Type: application/octet-stream\r\n\
         Transfer-Encoding: chunked\r\n\
         Connection: close\r\n\r\n"
    );
    stream.write_all(head.as_bytes()).await?;
    for chunk in chunks {
        let header = format!("{:x}\r\n", chunk.len());
        if stream.write_all(header.as_bytes()).await.is_err()
            || stream.write_all(chunk).await.is_err()
            || stream.write_all(b"\r\n").await.is_err()
        {
            break;
        }
        let _ = stream.flush().await;
    }
    let _ = stream.write_all(b"0\r\n\r\n").await;
    let _ = stream.flush().await;

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await?;
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("malformed HTTP response")?;
    let status_line = std::str::from_utf8(&raw[..split])?
        .lines()
        .next()
        .ok_or("missing HTTP status line")?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .ok_or("missing HTTP status code")?
        .parse()?;
    Ok((status, raw[split + 4..].to_vec()))
}

#[tokio::test]
async fn presigned_blob_tickets_stream_range_etag_disposition_and_enforce_live_revocation()
-> TestResult {
    use proto::control::BlobDisposition;

    let rig = GatewayTestRig::start().await?;
    let admin = rig.client(TOKEN_CONTROL)?;
    let http = reqwest::Client::builder().no_proxy().build()?;

    let payload = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let receipt = admin
        .blobs()
        .upload(BlobData::new(
            "application/octet-stream",
            Some("report.bin".to_owned()),
            Bytes::from_static(payload),
        ))
        .await?;

    // Mint a dedicated revocable token and presign an attachment download ticket.
    let created = admin
        .tokens()
        .create(&CreateTokenRequest {
            source_id: SourceId::new("web:viewer")?,
            planes: PlaneAccess::CONTROL_ONLY,
            label: Some("Web Viewer".to_owned()),
            ttl_secs: Some(600),
            extension: None,
        })
        .await?;
    let viewer = rig.client(&created.token)?;
    let presigned = viewer
        .blobs()
        .presign(&receipt.id, Some(60), BlobDisposition::Attachment)
        .await?;
    let ticket_url = format!("{}{}", rig.base_url, presigned.url_path);

    // 1. Unauthenticated browser-style HEAD + GET + Range 206 + ETag 304 with security headers.
    verify_presigned_http_streaming(&http, &ticket_url, payload).await?;

    // 2. Tampered ticket, wrong blob_id, and POST /v1/blobs?ticket= are rejected with 401.
    assert_eq!(
        http.get(format!("{ticket_url}tamper"))
            .send()
            .await?
            .status()
            .as_u16(),
        401
    );
    let other_blob = admin
        .blobs()
        .upload(BlobData::new(
            "text/plain",
            None,
            Bytes::from_static(b"other"),
        ))
        .await?;
    let wrong_blob_url = format!(
        "{}/v1/blobs/{}?ticket={}",
        rig.base_url, other_blob.id, presigned.ticket
    );
    assert_eq!(
        http.get(&wrong_blob_url).send().await?.status().as_u16(),
        401
    );
    let upload_with_ticket = http
        .post(format!(
            "{}/v1/blobs?ticket={}",
            rig.base_url, presigned.ticket
        ))
        .body("forbidden upload")
        .send()
        .await?;
    assert_eq!(upload_with_ticket.status().as_u16(), 401);

    // 3. Revoking the issuing token immediately kills active presigned ticket URLs.
    assert!(admin.tokens().revoke(&created.summary.id).await?);
    assert_eq!(http.get(&ticket_url).send().await?.status().as_u16(), 401);

    // 4. Typed SDK round-trips for whoami, filtered control.list, timeline.*, event.*, telemetry.*.
    verify_client_surface_sdk_round_trips(&admin).await?;
    Ok(())
}

async fn verify_presigned_http_streaming(
    http: &reqwest::Client,
    ticket_url: &str,
    payload: &[u8],
) -> TestResult {
    let head = http.head(ticket_url).send().await?;
    assert_eq!(head.status().as_u16(), 200);
    assert_eq!(
        head.headers()
            .get("referrer-policy")
            .and_then(|v| v.to_str().ok()),
        Some("no-referrer")
    );
    let get = http.get(ticket_url).send().await?;
    assert_eq!(get.status().as_u16(), 200);
    assert_eq!(
        get.headers()
            .get("referrer-policy")
            .and_then(|v| v.to_str().ok()),
        Some("no-referrer")
    );
    let disp = get
        .headers()
        .get("content-disposition")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        disp.contains("attachment") && disp.contains("report.bin"),
        "expected attachment Content-Disposition, got '{disp}'"
    );
    let etag = get
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .ok_or("missing ETag on presigned download")?
        .to_owned();
    assert_eq!(get.bytes().await?.as_ref(), payload);

    let partial = http
        .get(ticket_url)
        .header("range", "bytes=10-19")
        .send()
        .await?;
    assert_eq!(partial.status().as_u16(), 206);
    assert_eq!(partial.bytes().await?.as_ref(), &payload[10..=19]);

    let cached = http
        .get(ticket_url)
        .header("if-none-match", etag)
        .send()
        .await?;
    assert_eq!(cached.status().as_u16(), 304);
    Ok(())
}

async fn verify_client_surface_sdk_round_trips(admin: &gateway::OMachineClient) -> TestResult {
    use proto::control::{ControlListScope, EventGetRequest, EventSearchRequest};

    let who = admin.tokens().whoami().await?;
    assert_eq!(who.source_id.as_str(), "admin:ctrl");
    assert!(who.machine_id.is_some());

    let kernel_tl = admin
        .runtime()
        .controls_filtered(ControlListScope::Kernel, Some("timeline"))
        .await?;
    assert_eq!(kernel_tl.len(), 1);
    assert_eq!(kernel_tl[0].namespace, "timeline");

    let ctx_snap = admin.timeline().context("foreground", false).await?;
    assert_eq!(ctx_snap.timeline, "foreground");
    let surf_snap = admin.timeline().surface("foreground", false).await?;
    assert_eq!(surf_snap.timeline, "foreground");
    let _channels = admin.timeline().channels(Some(20)).await?;
    let missing = admin
        .timeline()
        .event_get(&EventGetRequest {
            timeline: "foreground".to_owned(),
            event_id: 999_999,
            around: 0,
        })
        .await?;
    assert!(missing.event.is_none());
    let search = admin
        .timeline()
        .event_search(&EventSearchRequest {
            timeline: "foreground".to_owned(),
            query: Some("nonexistent".to_owned()),
            kinds: Vec::new(),
            since_ms: None,
            until_ms: None,
            before_id: None,
            limit: Some(10),
        })
        .await?;
    assert_eq!(search.events.len(), 0);
    let _traces = admin
        .telemetry()
        .trace_list(None, None, None, Some(10))
        .await?;
    let _metrics = admin
        .telemetry()
        .metrics_series(None, None, Some(10))
        .await?;

    // UTF-8 / Chinese filenames round-trip cleanly across upload, HEAD, GET, and RFC 5987 presigned download.
    let utf8_name = "录屏2026-12-13 测试.mov";
    let utf8_bytes = Bytes::from_static(b"\x00\x00\x00\x14ftypqt  \x20\x05\x03\x00qt  ");
    let utf8_receipt = admin
        .blobs()
        .upload(BlobData::new(
            "video/quicktime",
            Some(utf8_name.to_owned()),
            utf8_bytes.clone(),
        ))
        .await?;
    assert_eq!(utf8_receipt.name.as_deref(), Some(utf8_name));

    let utf8_meta = admin.blobs().head(&utf8_receipt.id).await?;
    assert_eq!(utf8_meta.name.as_deref(), Some(utf8_name));

    let utf8_downloaded = admin.blobs().download(&utf8_receipt.id).await?;
    assert_eq!(utf8_downloaded.name.as_deref(), Some(utf8_name));
    assert_eq!(utf8_downloaded.bytes, utf8_bytes);

    let utf8_ticket = admin
        .blobs()
        .presign(
            &utf8_receipt.id,
            Some(60),
            proto::control::BlobDisposition::Attachment,
        )
        .await?;
    let utf8_ticket_url = format!("{}{}", admin.active_endpoint(), utf8_ticket.url_path);
    let utf8_resp = reqwest::Client::builder()
        .no_proxy()
        .build()?
        .get(&utf8_ticket_url)
        .send()
        .await?;
    assert_eq!(utf8_resp.status().as_u16(), 200);
    let utf8_cd = utf8_resp
        .headers()
        .get("content-disposition")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        utf8_cd.contains("filename*=UTF-8''") && utf8_cd.contains("%E5%BD%95%E5%B1%8F"),
        "expected RFC 5987 UTF-8 Content-Disposition, got '{utf8_cd}'"
    );
    Ok(())
}

#[tokio::test]
async fn text_blobs_append_utf8_charset_without_mutating_binary_or_explicit_charset() -> TestResult
{
    let rig = GatewayTestRig::start().await?;
    let admin = rig.client(TOKEN_CONTROL)?;
    let http = reqwest::Client::builder().no_proxy().build()?;

    let md_receipt = admin
        .blobs()
        .upload(BlobData::new(
            "text/markdown",
            Some("brief-中文.md".to_owned()),
            Bytes::from_static("# 焊接简报\n\n纯 UTF-8 无 BOM".as_bytes()),
        ))
        .await?;
    let md_ticket = admin
        .blobs()
        .presign(
            &md_receipt.id,
            Some(60),
            proto::control::BlobDisposition::Inline,
        )
        .await?;
    let md_resp = http
        .get(format!("{}{}", admin.active_endpoint(), md_ticket.url_path))
        .send()
        .await?;
    assert_eq!(md_resp.status().as_u16(), 200);
    assert_eq!(
        md_resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("text/markdown; charset=utf-8")
    );

    let txt_receipt = admin
        .blobs()
        .upload(BlobData::new(
            "text/plain",
            Some("notes.txt".to_owned()),
            Bytes::from_static("无 BOM 中文纯文本".as_bytes()),
        ))
        .await?;
    let txt_head = http
        .head(format!("{}/v1/blobs/{}", rig.base_url, txt_receipt.id))
        .header("authorization", format!("Bearer {TOKEN_CONTROL}"))
        .send()
        .await?;
    assert_eq!(txt_head.status().as_u16(), 200);
    assert_eq!(
        txt_head
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("text/plain; charset=utf-8")
    );

    let explicit_receipt = admin
        .blobs()
        .upload(BlobData::new(
            "text/plain; charset=iso-8859-1",
            Some("legacy.txt".to_owned()),
            Bytes::from_static(b"ascii"),
        ))
        .await?;
    let explicit_resp = http
        .get(format!("{}/v1/blobs/{}", rig.base_url, explicit_receipt.id))
        .header("authorization", format!("Bearer {TOKEN_CONTROL}"))
        .send()
        .await?;
    assert_eq!(
        explicit_resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("text/plain; charset=iso-8859-1")
    );

    let bin_receipt = admin
        .blobs()
        .upload(BlobData::new(
            "application/octet-stream",
            Some("raw.bin".to_owned()),
            Bytes::from_static(b"\x01\x02\x03"),
        ))
        .await?;
    let bin_resp = http
        .get(format!("{}/v1/blobs/{}", rig.base_url, bin_receipt.id))
        .header("authorization", format!("Bearer {TOKEN_CONTROL}"))
        .send()
        .await?;
    assert_eq!(
        bin_resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("application/octet-stream")
    );
    Ok(())
}

#[tokio::test]
async fn blob_upload_with_progress_streams_chunks_monotonically_and_matches_digest()
-> Result<(), Box<dyn std::error::Error>> {
    let rig = GatewayTestRig::start().await?;
    let admin = rig.client(TOKEN_CONTROL)?;

    let payload_len = 200 * 1024 + 37;
    let payload: Vec<u8> = (0..payload_len)
        .map(|i| u8::try_from((i * 31) % 251).unwrap_or(0))
        .collect();
    let ticks = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(u64, u64)>::new()));
    let ticks_cb = std::sync::Arc::clone(&ticks);

    let receipt = admin
        .blobs()
        .upload_with_progress(
            BlobData::new(
                "application/octet-stream",
                Some("streamed.bin".to_owned()),
                Bytes::from(payload.clone()),
            ),
            move |sent, total| {
                ticks_cb
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push((sent, total));
            },
        )
        .await?;

    let expected_len = u64::try_from(payload_len)?;
    assert_eq!(receipt.size_bytes, expected_len);
    assert_eq!(receipt.name.as_deref(), Some("streamed.bin"));

    let recorded = ticks
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert!(
        recorded.len() >= 3,
        "expected initial, intermediate, and final progress ticks, got {recorded:?}"
    );
    assert_eq!(recorded.first().copied(), Some((0, expected_len)));
    assert_eq!(recorded.last().copied(), Some((expected_len, expected_len)));
    for pair in recorded.windows(2) {
        assert!(pair[0].0 <= pair[1].0 && pair[0].1 == expected_len && pair[1].1 == expected_len);
    }

    let downloaded = admin.blobs().download(&receipt.id).await?;
    assert_eq!(downloaded.bytes.as_ref(), payload.as_slice());
    Ok(())
}
