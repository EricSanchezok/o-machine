// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_homie_core::contract::{
    AttachmentQuery, BlobDownloadInput, BlobOpenNativeInput, BlobPresignInput, BlobPreviewInput,
    BlobReadTextInput, BlobUploadStage, ChatHistoryInput, ChatMessageRole, ChatPart, HomieEvent,
    PreviewSize, SendMessageInput,
};
use proto::attachment::AttachmentCategory;
use proto::control::{EventAppendRequest, EventAppendRole};
use proto::event::{BlobData, Part};

use crate::{
    TestResult,
    harness::{
        HomieTestRig, ScriptedStep, advance_past_epoch_ms, now_epoch_ms, text_turn,
        wait_for_connected, wait_for_event,
    },
};

async fn append(rig: &HomieTestRig, channel: &str, parts: Vec<Part>) -> TestResult<u64> {
    Ok(rig
        .admin_client()?
        .timeline()
        .append(&EventAppendRequest {
            timeline: format!("channel:{channel}"),
            role: EventAppendRole::Assistant,
            parts,
            source_id: None,
            source_kind: None,
            interrupted: false,
            idempotency_key: None,
            reply_to: None,
            meta: proto::Map::default(),
        })
        .await?
        .event_id)
}

#[tokio::test]
async fn scan_preserves_occurrences_sparse_pages_and_channel_boundaries() -> TestResult {
    let rig = HomieTestRig::start().await?;
    let (_dir, runtime, _rx) = rig.pair_fresh_homie("library").await?;
    let channel = runtime.machine_snapshot().machines[0].source_id.clone();
    let admin = rig.admin_client()?;
    let text = admin
        .blobs()
        .upload(BlobData::new("text/plain", None, b"route".to_vec()))
        .await?;
    let part = |name: &str| Part::blob(text.id.clone(), "text/plain", Some(name.into()));
    let event = append(
        &rig,
        &channel,
        vec![
            Part::text("雪山 TOur"),
            part("Route A.txt"),
            part("Route B.txt"),
        ],
    )
    .await?;
    append(&rig, "other:channel", vec![part("private.txt")]).await?;
    for _ in 0..64 {
        append(&rig, &channel, vec![Part::text("no attachments")]).await?;
    }

    let mut query = AttachmentQuery {
        search: "山 tour".into(),
        category: Some(AttachmentCategory::Document),
        ..Default::default()
    };
    let first = runtime.chat_attachments(&query).await?;
    assert!(first.items.is_empty());
    assert!(first.next_before_id.is_some());
    query.before_id = first.next_before_id;
    assert!(runtime.chat_attachments(&query).await.is_err());
    query.session = Some(first.session);
    let older = runtime.chat_attachments(&query).await?;
    assert_eq!(older.items.len(), 2);
    assert_eq!(older.items[0].reference.event_id, event.to_string());
    assert_eq!(older.items[0].reference.part_index, 1);
    assert_eq!(older.items[1].reference.part_index, 2);
    assert_eq!(
        older.items[1].reference.blob_id,
        older.items[0].reference.blob_id
    );
    query.search = "route B".into();
    let matched = runtime.chat_attachments(&query).await?;
    assert_eq!(matched.items.len(), 1);
    assert_eq!(matched.items[0].name.as_deref(), Some("Route B.txt"));
    query.search = String::new();
    assert_eq!(runtime.chat_attachments(&query).await?.items.len(), 2);
    query.category = Some(AttachmentCategory::Photo);
    assert!(runtime.chat_attachments(&query).await?.items.is_empty());
    let reference = &matched.items[0].reference;
    assert_eq!(
        runtime.chat_attachment_source(reference).await?.id,
        format!("ev_{event}")
    );
    let mut forged = reference.clone();
    forged.part_index = 0;
    assert!(runtime.stage_history_attachment(&forged).await.is_err());
    forged.part_index = 2;
    forged.blob_id = format!("sha256:{}", "a".repeat(64));
    assert!(runtime.chat_attachment_source(&forged).await.is_err());
    assert!(runtime.blob_upload_snapshot().is_empty());

    let ready = runtime.stage_history_attachment(reference).await?;
    assert_eq!(ready.stage, BlobUploadStage::Ready);
    assert_eq!(ready.session.as_ref(), Some(&reference.session));
    assert!(ready.local_path.is_empty());
    assert_eq!(ready.original_bytes, 5);
    assert_eq!(ready.name, "Route B.txt");
    assert!(runtime.retry_blob_upload(&ready.upload_id).is_err());
    rig.oracle.push(ScriptedStep::turn(text_turn("done")));
    let sent = runtime
        .send_message(&SendMessageInput {
            text: "reuse".into(),
            upload_ids: vec![ready.upload_id],
            urgent: false,
            reply_to: None,
        })
        .await?;
    let message = sent
        .messages
        .iter()
        .rev()
        .find(|message| message.role == ChatMessageRole::User)
        .ok_or("missing user message")?;
    assert!(message.parts.iter().any(|part| {
        matches!(part, ChatPart::Attachment { name: Some(name), blob_id, .. }
            if name == "Route B.txt" && blob_id == &reference.blob_id)
    }));
    assert!(runtime.blob_upload_snapshot().is_empty());
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn reconnect_revokes_cached_native_files_and_pending_draft_actions() -> TestResult {
    let rig = HomieTestRig::start().await?;
    let (_dir, runtime, mut rx) = rig.pair_fresh_homie("reconnect").await?;
    let channel = runtime.machine_snapshot().machines[0].source_id.clone();
    let text = rig
        .admin_client()?
        .blobs()
        .upload(BlobData::new("text/plain", None, b"route".to_vec()))
        .await?;
    append(
        &rig,
        &channel,
        vec![Part::blob(text.id, "text/plain", Some("Trip.txt".into()))],
    )
    .await?;
    let page = runtime
        .chat_attachments(&AttachmentQuery::default())
        .await?;
    let query = AttachmentQuery {
        session: Some(page.session),
        ..Default::default()
    };
    let reference = &page.items[0].reference;
    let read = BlobReadTextInput {
        blob_id: reference.blob_id.clone(),
        session: Some(reference.session.clone()),
        max_bytes: None,
    };
    assert_eq!(runtime.read_blob_text(&read).await?.text, "route");
    let open = BlobOpenNativeInput {
        blob_id: read.blob_id.clone(),
        session: read.session.clone(),
        suggested_name: page.items[0].name.clone(),
        mime: Some(page.items[0].mime.clone()),
    };
    let cached = runtime.prepare_native_blob_file(&open).await?;
    assert_eq!(std::fs::read_to_string(cached.opened_path)?, "route");
    let stale = runtime.stage_history_attachment(reference).await?;
    let mut sign = BlobPresignInput {
        session: runtime.machine_snapshot().session,
        blob_id: reference.blob_id.clone(),
        force_refresh: false,
        previous_local_handle: None,
    };
    assert_eq!(sign.session, query.session);
    runtime
        .load_history(&ChatHistoryInput {
            before_id: Some(reference.event_id.parse::<u64>()? + 1),
            limit: Some(1),
        })
        .await?;
    let old_presign = runtime.presign_blob(&sign).await?;
    let old_presign_ms = now_epoch_ms();
    let mut events = rx.resubscribe();
    let reconnect = runtime.reconnect_machine()?;
    assert_ne!(sign.session, reconnect.session);
    assert!(
        runtime.presign_blob(&sign).await.is_err(),
        "stale direct requests must fail before a cache hit or an HTTP read"
    );
    wait_for_event(&mut events, "republished channel without stale tickets", |event| {
        let HomieEvent::ChatChanged(chat) = event else { return false };
        chat.messages.iter().flat_map(|message| &message.parts).any(|part| {
            matches!(part, ChatPart::Attachment { blob_id, presigned_url: None, .. } if *blob_id == sign.blob_id)
        })
    }).await?;
    wait_for_connected(&runtime, &mut rx).await?;
    sign.session = reconnect.session;
    advance_past_epoch_ms(old_presign_ms).await;
    let refreshed = runtime.presign_blob(&sign).await?;
    assert!(refreshed.expires_at_ms > old_presign.expires_at_ms);
    assert_ne!(refreshed.presigned_url, old_presign.presigned_url);
    assert!(runtime.chat_attachments(&query).await.is_err());
    assert!(runtime.stage_history_attachment(reference).await.is_err());
    assert!(runtime.chat_attachment_source(reference).await.is_err());
    assert!(runtime.read_blob_text(&read).await.is_err());
    assert!(runtime.prepare_native_blob_file(&open).await.is_err());
    assert!(
        runtime
            .download_blob(&BlobDownloadInput {
                session: open.session,
                blob_id: open.blob_id,
                suggested_name: open.suggested_name,
                mime: open.mime,
            })
            .await
            .is_err()
    );
    assert!(runtime.retry_blob_upload(&stale.upload_id).is_err());
    let invalidated = runtime.blob_upload_snapshot();
    assert_eq!(invalidated.len(), 1);
    assert!(invalidated[0].session.is_none());
    assert!(invalidated[0].blob_id.is_none());
    runtime.cancel_blob_upload(&stale.upload_id);
    assert!(runtime.blob_upload_snapshot().is_empty());
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn preview_handles_cannot_be_promoted_or_reused_after_reconnect() -> TestResult {
    let rig = HomieTestRig::start().await?;
    let (_dir, runtime, mut rx) = rig.pair_fresh_homie("preview").await?;
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::RgbImage::new(1600, 800).write_to(&mut bytes, image::ImageFormat::Png)?;
    let admin = rig.admin_client()?;
    let image = admin
        .blobs()
        .upload(BlobData::new("image/png", None, bytes.into_inner()))
        .await?;
    let page = runtime
        .chat_attachments(&AttachmentQuery::default())
        .await?;
    let mut input = BlobPreviewInput {
        session: page.session,
        blob_id: image.id.to_string(),
        size: PreviewSize::Thumbnail,
    };
    let mut paths = Vec::new();
    for (size, edge) in [(PreviewSize::Thumbnail, 384), (PreviewSize::Viewer, 1280)] {
        input.size = size;
        let url = runtime.blob_preview_url(&input)?;
        assert!(!url.contains("ticket="));
        let path = &url[url.find("/v1/blobs/").ok_or("no local path")?..];
        let response = runtime.fetch_protocol_blob("GET", path, None).await;
        assert_eq!(response.status, 200);
        assert!(!response.accept_ranges);
        let head = runtime.fetch_protocol_blob("HEAD", path, None).await;
        assert!(head.body.is_empty());
        assert_eq!(head.content_length, response.content_length);
        assert_eq!(image::load_from_memory(&response.body)?.width(), edge);
        let (_, handle) = path.split_once("?handle=").ok_or("missing handle")?;
        assert!(
            runtime
                .presign_blob(&BlobPresignInput {
                    session: None,
                    blob_id: input.blob_id.clone(),
                    force_refresh: true,
                    previous_local_handle: Some(handle.to_owned()),
                })
                .await
                .is_err()
        );
        paths.push(path.to_owned());
    }
    runtime.reconnect_machine()?;
    wait_for_connected(&runtime, &mut rx).await?;
    assert!(runtime.blob_preview_url(&input).is_err());
    for path in paths {
        assert_eq!(
            runtime.fetch_protocol_blob("GET", &path, None).await.status,
            403
        );
    }
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn data_only_can_use_known_chat_files_without_browsing_control_history() -> TestResult {
    use o_machine_homie_core::{
        HomieLayout, HomieRuntime,
        contract::{PairMachineInput, SettingsPatchInput},
    };
    let rig = HomieTestRig::start().await?;
    let admin = rig.admin_client()?;
    let mut request = gateway::CreatePairingRequest::full_peer();
    request.planes = proto::PlaneAccess::DATA_ONLY;
    let ticket = admin.pairing().create(&request).await?;
    let root = tempfile::tempdir()?;
    let runtime = HomieRuntime::with_options(HomieLayout::new(root.path()), None, None);
    let mut updates = runtime.subscribe();
    let _ = runtime
        .pair_machine(&PairMachineInput {
            pairing_uri: ticket.uri,
            machine_name: Some("display".into()),
            label: None,
            device_label: Some("Chat Display".into()),
            allow_insecure_http: false,
        })
        .await?;
    wait_for_connected(&runtime, &mut updates).await?;
    assert!(
        runtime
            .chat_attachments(&AttachmentQuery::default())
            .await
            .is_err()
    );
    let receipt = admin
        .blobs()
        .upload(BlobData::new(
            "text/plain",
            Some("brief.txt".into()),
            b"hello".to_vec(),
        ))
        .await?;
    let blob_id = receipt.id.to_string();
    let text = runtime
        .read_blob_text(&BlobReadTextInput {
            session: None,
            blob_id: blob_id.clone(),
            max_bytes: None,
        })
        .await?;
    assert_eq!(text.text, "hello");
    let opened = runtime
        .prepare_native_blob_file(&BlobOpenNativeInput {
            session: None,
            blob_id: blob_id.clone(),
            suggested_name: None,
            mime: None,
        })
        .await?;
    assert_eq!(std::fs::read(opened.opened_path)?, b"hello");
    let downloads = tempfile::tempdir()?;
    runtime.approve_download_directory(downloads.path());
    let _ = runtime.patch_settings(&SettingsPatchInput {
        download_dir: Some(downloads.path().display().to_string()),
        ..SettingsPatchInput::default()
    })?;
    let download = runtime
        .download_blob(&BlobDownloadInput {
            session: None,
            blob_id,
            suggested_name: None,
            mime: None,
        })
        .await?;
    assert_eq!(std::fs::read(download.saved_path)?, b"hello");
    Ok(())
}
