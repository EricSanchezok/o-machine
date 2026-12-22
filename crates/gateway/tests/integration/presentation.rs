// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Authenticated projection of shared history across Control, Data and Signal.

use gateway::protocol::{HEADER_PRESENTATION_FORMATS, PATH_CONTROL};
use gateway::{
    BotPatch, ClientConfig, CodecKind, GatewayError, OMachineClient, Presentation,
    PresentationDocument, PresentationFormats,
};
use kernel::gateway::TokenPolicy;
use proto::control::{
    BotSpawnRequest, EventAppendRequest, EventAppendRole, EventGetRequest, EventPage,
    EventSearchRequest, TimelineSubmitRequest,
};
use proto::event::{BlobData, Event, Part, Priority, StreamFrame};
use proto::presentation::{MAX_PRESENTATION_BYTES, PRESENTATION_MIME};
use proto::signal::{Signal, SignalFilter, SignalTopic};
use proto::wire::{ControlResponse, DataServerFrame, SignalServerFrame};
use proto::{BlobId, ExtensionId, ExtensionPermissions, Map, SourceId, SyscallScope};
use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

use crate::TestResult;
use crate::harness::{GatewayTestRig, TOKEN_FULL, timeout_op};

const CHANNEL: &str = "channel:ops:root";

fn document() -> PresentationDocument {
    PresentationDocument {
        version: 1,
        format: "json-render".into(),
        assets: vec![],
        content: Map::from_iter([("title".to_owned(), json!("Only inside the document"))]),
    }
}

fn append_request(parts: Vec<Part>) -> EventAppendRequest {
    EventAppendRequest {
        timeline: CHANNEL.to_owned(),
        role: EventAppendRole::Assistant,
        parts,
        source_kind: None,
        source_id: None,
        interrupted: false,
        idempotency_key: Some("summary".into()),
        reply_to: None,
        meta: Map::new(),
    }
}

fn reader(
    rig: &GatewayTestRig,
    token: &str,
    formats: &str,
) -> Result<OMachineClient, Box<dyn std::error::Error>> {
    let formats = formats.parse()?;
    rig.client_with(token, |config| {
        config.presentation_formats = formats;
        config.codec = CodecKind::GzipJson;
        config.auth_via_subprotocol = true;
    })
}

fn assert_message(event: &Event, id: u64, expected: &[Part]) {
    assert_eq!(event.id, id);
    assert_eq!(event.kind.message_parts(), expected);
}

#[tokio::test]
async fn one_event_is_projected_per_connection_for_live_push_signal_and_replay() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    rig.kernel.gateway().set_memory_token(
        "limited",
        TokenPolicy::data_only(SourceId::new("ops:root")?),
    )?;
    let rich = reader(&rig, TOKEN_FULL, "chart,json-render")?;
    let legacy = rig.client(TOKEN_FULL)?;
    let limited = reader(&rig, "limited", "json-render")?;
    let mut live = rich.connect_data("phone").await?;
    let mut plain = legacy.connect_data("desktop").await?;
    let mut restricted = limited.connect_data("phone").await?;
    let filter = SignalFilter::topics([SignalTopic::Events]);
    let mut rich_signals = rich.connect_signals(filter.clone()).await?;
    let mut plain_signals = legacy.connect_signals(filter).await?;

    let file = rich
        .blobs()
        .upload(BlobData::new("text/plain", None, b"details".as_slice()))
        .await?;
    let reference = rich.blobs().upload_presentation(&document()).await?;
    let fallback = vec![
        Part::text("Summary"),
        Part::blob(file.id, file.mime, None),
        Part::data("metadata", json!({"format":"json-render"})),
    ];
    let mut parts = fallback.clone();
    parts.push(reference.clone().into_part());
    let request = append_request(parts.clone());
    let receipt = rich.timeline().append(&request).await?;
    let id = receipt.event_id;
    assert!(receipt.created);
    assert!(!rich.timeline().append(&request).await?.created);

    for (connection, expected) in [
        (&mut plain, &fallback),
        (&mut live, &parts),
        (&mut restricted, &fallback),
    ] {
        let frame = timeout_op("live message", connection.recv())
            .await?
            .ok_or("closed")??;
        let DataServerFrame::Event { event } = frame else {
            return Err("missing live event".into());
        };
        assert_message(&event, id, expected);
        connection.sync(0, 1).await?;
        let frame = timeout_op("replayed message", connection.recv())
            .await?
            .ok_or("closed")??;
        let DataServerFrame::Sync { events, has_more } = frame else {
            return Err("missing replay".into());
        };
        assert!(!has_more);
        assert_eq!(events, vec![event]);
    }
    for (signals, expected) in [(&mut plain_signals, &fallback), (&mut rich_signals, &parts)] {
        let frame = timeout_op("event signal", signals.recv())
            .await?
            .ok_or("closed")??;
        let SignalServerFrame::Signal {
            signal:
                Signal::EventAppended {
                    event,
                    standalone: true,
                },
        } = frame
        else {
            return Err("missing standalone event signal".into());
        };
        assert_message(&event, id, expected);
    }
    restricted
        .send("forbidden", parts.clone(), Priority::Normal)
        .await?;
    let denied = timeout_op("unauthorized delivery", restricted.recv())
        .await?
        .ok_or("closed")??;
    assert!(
        matches!(denied, DataServerFrame::Stream { frame: StreamFrame::Error { ref code, .. }, .. } if code == "unauthorized")
    );
    live.close().await;
    let mut reconnected = rich.connect_data("phone").await?;
    reconnected.sync(0, 10).await?;
    let frame = timeout_op("reconnected", reconnected.recv())
        .await?
        .ok_or("closed")??;
    let DataServerFrame::Sync { events, .. } = frame else {
        return Err("missing reconnect history".into());
    };
    assert_eq!(events.len(), 1);
    assert_message(&events[0], id, &parts);
    assert_eq!(
        rich.blobs().download_presentation(&reference).await?,
        document()
    );
    Ok(())
}

#[tokio::test]
async fn history_readers_keep_pagination_neighborhoods_and_the_original_event_intact() -> TestResult
{
    let rig = GatewayTestRig::start().await?;
    let rich = reader(&rig, TOKEN_FULL, "json-render")?;
    let other = reader(&rig, TOKEN_FULL, "chart")?;
    let legacy = rig.client(TOKEN_FULL)?;
    let reference = rich.blobs().upload_presentation(&document()).await?;
    let parts = vec![Part::text("Summary"), reference.into_part()];
    let mut request = append_request(parts.clone());
    let first = rich.timeline().append(&request).await?;
    request.idempotency_key = Some("reply".into());
    request.reply_to = Some(first.event_id);
    request.interrupted = true;
    let second = rich.timeline().append(&request).await?;
    let get = EventGetRequest {
        timeline: CHANNEL.into(),
        event_id: first.event_id,
        around: 1,
    };
    let search: EventSearchRequest =
        serde_json::from_value(json!({"timeline":CHANNEL, "query":"Summary", "limit":1}))?;

    for (client, expected) in [
        (&other, &parts[..1]),
        (&legacy, &parts[..1]),
        (&rich, &parts[..]),
    ] {
        let api = client.timeline();
        let page = api.events_since(CHANNEL, 0, Some(1)).await?;
        assert!(page.has_more);
        assert_message(&page.events[0], first.event_id, expected);
        let found = api.event_get(&get).await?;
        assert_message(
            &found.event.ok_or("event missing")?,
            first.event_id,
            expected,
        );
        assert_eq!(found.context.len(), 2);
        assert_message(&found.context[0], first.event_id, expected);
        assert_message(&found.context[1], second.event_id, expected);
        assert_eq!(found.context[1].reply_to, Some(first.event_id));
        assert!(!found.context[0].interrupted);
        assert!(found.context[1].interrupted);
        let matches = api.event_search(&search).await?;
        assert!(matches.has_more);
        assert_message(&matches.events[0], second.event_id, expected);
        let page = api.events_before(CHANNEL, None, None).await?;
        assert_eq!(found.context, page.events);
    }
    Ok(())
}

#[tokio::test]
async fn bot_signals_and_anchors_obey_the_same_reader_contract() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let rich = reader(&rig, TOKEN_FULL, "json-render")?;
    let legacy = rig.client(TOKEN_FULL)?;
    let reference = rich.blobs().upload_presentation(&document()).await?;
    let bot = rich
        .bots()
        .spawn(&BotSpawnRequest::new("review", "Read a document"))
        .await?;
    let filter = SignalFilter::topics([SignalTopic::Events]).with_bot_ids([bot.id.clone()]);
    let mut signals = rich.connect_signals(filter.clone()).await?;
    let mut legacy_signals = legacy.connect_signals(filter).await?;
    let mut turns = rich
        .connect_signals(SignalFilter::topics([SignalTopic::Turns]).with_bot_ids([bot.id.clone()]))
        .await?;
    let req = proto::control::BotTalkRequest {
        bot_id: bot.id.clone(),
        parts: vec![
            Part::text("Check these figures"),
            reference.clone().into_part(),
        ],
        priority: Priority::Normal,
        idempotency_key: Some("check-figures".into()),
    };
    assert!(rich.bots().talk(&req).await?.created);
    assert!(!rich.bots().talk(&req).await?.created);
    // The event signal precedes the anchor update. Wait for the turn boundary before reading it.
    let finished = timeout_op("Bot turn", turns.recv())
        .await?
        .ok_or("closed")??;
    assert!(matches!(
        finished,
        SignalServerFrame::Signal {
            signal: Signal::TurnFinished { .. }
        }
    ));
    for (client, connection, expected) in [
        (&legacy, &mut legacy_signals, None),
        (&rich, &mut signals, Some(reference)),
    ] {
        let frame = timeout_op("Bot signal", connection.recv())
            .await?
            .ok_or("closed")??;
        let SignalServerFrame::Signal {
            signal: Signal::EventAppended { event, .. },
        } = frame
        else {
            return Err("missing Bot event".into());
        };
        let parts = event.kind.message_parts();
        assert_eq!(Presentation::from_message(parts)?, expected);
        let record = client.bots().get(&bot.id).await?.ok_or("missing Bot")?;
        let anchor = record.anchor.ok_or("missing anchor")?;
        assert_eq!(anchor.event_id, event.id);
        assert_eq!(anchor.parts, parts);
    }
    Ok(())
}

#[tokio::test]
async fn a_declared_format_does_not_grant_storage_to_a_scoped_extension() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let operator = reader(&rig, TOKEN_FULL, "json-render")?;
    let reference = operator.blobs().upload_presentation(&document()).await?;
    let mut permissions = ExtensionPermissions::minimal(ExtensionId::new("reports")?);
    permissions
        .syscalls
        .extend([SyscallScope::TimelineRead, SyscallScope::TimelineAppend]);
    rig.kernel
        .gateway()
        .set_memory_token("reports", TokenPolicy::extension(permissions.clone()))?;
    let limited = reader(&rig, "reports", "json-render")?;
    let mut request = append_request(vec![Part::text("Report"), reference.clone().into_part()]);
    request.timeline = "channel:ext:reports".into();
    assert!(limited.timeline().append(&request).await.is_err());
    assert!(
        limited
            .blobs()
            .download_presentation(&reference)
            .await
            .is_err()
    );
    assert!(!operator.blobs().head(&reference.blob_id).await?.pinned);
    permissions.syscalls.insert(SyscallScope::Storage);
    rig.kernel
        .gateway()
        .set_memory_token("reports-storage", TokenPolicy::extension(permissions))?;
    let producer = reader(&rig, "reports-storage", "json-render")?;
    let receipt = producer.timeline().append(&request).await?;
    assert!(receipt.created);
    let fallback = limited
        .timeline()
        .events_since(&request.timeline, 0, None)
        .await?;
    assert_message(&fallback.events[0], receipt.event_id, &request.parts[..1]);
    let original = producer
        .timeline()
        .events_since(&request.timeline, 0, None)
        .await?;
    assert_message(&original.events[0], receipt.event_id, &request.parts);
    Ok(())
}

#[tokio::test]
async fn speculative_telemetry_does_not_deliver_document_ids_to_other_channels() -> TestResult {
    use crate::harness::{ScriptedStep, TOKEN_DATA, call_turn, text_turn};

    let rig = GatewayTestRig::start().await?;
    let rich = reader(&rig, TOKEN_FULL, "json-render")?;
    let reference = rich.blobs().upload_presentation(&document()).await?;
    let recipient = rich.connect_data("phone").await?;
    let mut observer = rig.client(TOKEN_DATA)?.connect_data("other").await?;
    rig.oracle.push(ScriptedStep::turn(call_turn("costs", "send", json!({
        "target": "ops:root", "text": "The costs are correct", "presentation": reference.blob_id,
    }))));
    rig.oracle.push(ScriptedStep::turn(text_turn("Replied")));
    recipient
        .send("ask", vec![Part::text("Check the costs")], Priority::Normal)
        .await?;
    let mut saw_call = false;
    loop {
        let frame = timeout_op("observer telemetry", observer.recv())
            .await?
            .ok_or("observer closed")??;
        assert!(!serde_json::to_string(&frame)?.contains(reference.blob_id.as_str()));
        let DataServerFrame::Stream { frame, .. } = frame else {
            return Err("cross-channel message".into());
        };
        match frame {
            StreamFrame::CapabilityCall { args, .. } => {
                assert_eq!(args["target"], "ops:root");
                assert!(args.get("presentation").is_none());
                saw_call = true;
            }
            StreamFrame::End { .. } => break,
            _ => {}
        }
    }
    assert!(saw_call);
    let page = rich.timeline().events_since(CHANNEL, 0, None).await?;
    assert_eq!(page.events.len(), 2);
    assert_eq!(
        Presentation::from_message(page.events[1].kind.message_parts())?,
        Some(reference)
    );
    recipient.close().await;
    Ok(())
}

#[tokio::test]
async fn data_send_and_timeline_submit_share_reference_and_reply_semantics() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let rich = reader(&rig, TOKEN_FULL, "json-render")?;
    let reference = rich.blobs().upload_presentation(&document()).await?;
    let mut data = rich.connect_data("phone").await?;
    let original = vec![Part::text("Start"), reference.clone().into_part()];
    data.send("start", original.clone(), Priority::Normal)
        .await?;
    let frame = timeout_op("send receipt", data.recv())
        .await?
        .ok_or("closed")??;
    let DataServerFrame::Ack {
        idempotency_key,
        event_id,
    } = frame
    else {
        return Err("expected persistence receipt before delivery".into());
    };
    assert_eq!(idempotency_key, "start");
    let reply = vec![Part::text("Follow-up"), reference.clone().into_part()];
    let mut submit = TimelineSubmitRequest {
        parts: reply.clone(),
        priority: Priority::Normal,
        source_kind: Some("phone".into()),
        source_id: Some(SourceId::new("ops:root")?),
        idempotency_key: Some("follow-up".into()),
        reply_to: Some(event_id),
        meta: Map::new(),
    };
    let receipt = rich.timeline().submit(&submit).await?;
    assert!(receipt.created);
    assert!(!rich.timeline().submit(&submit).await?.created);

    // A valid ID with a different claimed format cannot be used to override the renderer.
    let forged = Presentation {
        format: "chart".into(),
        ..reference
    };
    assert!(rich.blobs().download_presentation(&forged).await.is_err());
    submit.idempotency_key = Some("invalid".into());
    submit.parts = vec![Part::text("Untrusted"), forged.into_part()];
    assert!(rich.timeline().submit(&submit).await.is_err());
    let page = rich.timeline().events_since(CHANNEL, 0, None).await?;
    assert_eq!(page.events.len(), 2);
    assert_message(&page.events[0], event_id, &original);
    assert_message(&page.events[1], receipt.event_id, &reply);
    assert_eq!(page.events[1].reply_to, Some(event_id));
    Ok(())
}

#[tokio::test]
async fn malformed_or_repeated_format_headers_select_text_without_changing_history() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let rich = reader(&rig, TOKEN_FULL, "json-render")?;
    let reference = rich.blobs().upload_presentation(&document()).await?;
    let parts = vec![Part::text("Text"), reference.into_part()];
    let receipt = rich
        .timeline()
        .append(&append_request(parts.clone()))
        .await?;
    let http = reqwest::Client::new();
    for (advertisements, expected) in [
        (vec!["json-render,*"], &parts[..1]),
        (vec!["json-render", "chart"], &parts[..1]),
        (vec!["invalid,"], &parts[..1]),
        (vec!["chart, json-render"], &parts[..]),
    ] {
        let mut request = http
            .post(format!("{}{PATH_CONTROL}", rig.base_url))
            .bearer_auth(TOKEN_FULL)
            .header("content-type", "application/json")
            .body(json!({"op":"event.list","payload":{"timeline":CHANNEL}}).to_string());
        for value in advertisements {
            request = request.header(HEADER_PRESENTATION_FORMATS, value);
        }
        let bytes = request.send().await?.error_for_status()?.bytes().await?;
        let response: ControlResponse = serde_json::from_slice(&bytes)?;
        assert!(response.ok);
        let page: EventPage = serde_json::from_value(response.payload)?;
        assert_eq!(page.events.len(), 1);
        assert_message(&page.events[0], receipt.event_id, expected);
    }
    Ok(())
}

#[tokio::test]
async fn upload_presentation_rejects_mime_deduplication_collision() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let rich = reader(&rig, TOKEN_FULL, "json-render")?;
    let doc = document();
    let raw_bytes = doc.to_blob()?.bytes;

    // Pre-populate the exact content digest with a different MIME type.
    let existing = rich
        .blobs()
        .upload(BlobData::new("application/json", None, raw_bytes))
        .await?;
    assert_eq!(existing.mime, "application/json");

    // Uploading the same document as a presentation must detect the preserved wrong MIME.
    let Err(err) = rich.blobs().upload_presentation(&doc).await else {
        return Err("MIME collision must reject presentation upload".into());
    };
    assert!(matches!(err, GatewayError::Codec(_)), "unexpected: {err}");
    Ok(())
}

async fn spawn_mock_blob_server(raw_response: Vec<u8>) -> Result<String, std::io::Error> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let mut req_buf = [0_u8; 2048];
            let _ = stream.read(&mut req_buf).await;
            let _ = stream.write_all(&raw_response).await;
            let _ = stream.shutdown().await;
        }
    });
    Ok(format!("http://{addr}"))
}

#[tokio::test]
async fn download_presentation_rejects_oversized_wrong_mime_and_tampered_responses() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let rich = reader(&rig, TOKEN_FULL, "json-render")?;
    let doc = document();
    let doc_bytes = doc.to_blob()?.bytes;

    // 1. Real server: wrong MIME type on GET response.
    let wrong_mime_receipt = rich
        .blobs()
        .upload(BlobData::new("application/json", None, doc_bytes.clone()))
        .await?;
    let wrong_mime_ref = Presentation {
        version: 1,
        format: "json-render".into(),
        blob_id: wrong_mime_receipt.id,
    };
    let Err(err) = rich.blobs().download_presentation(&wrong_mime_ref).await else {
        return Err("wrong MIME must be rejected".into());
    };
    assert!(matches!(err, GatewayError::Codec(_)), "unexpected: {err}");

    // 2. Real server: oversized blob (> MAX_PRESENTATION_BYTES) rejected via upfront Content-Length.
    let oversized_bytes = vec![b'x'; MAX_PRESENTATION_BYTES + 1];
    let oversized_receipt = rich
        .blobs()
        .upload(BlobData::new(PRESENTATION_MIME, None, oversized_bytes))
        .await?;
    let oversized_ref = Presentation {
        version: 1,
        format: "json-render".into(),
        blob_id: oversized_receipt.id,
    };
    let Err(err) = rich.blobs().download_presentation(&oversized_ref).await else {
        return Err("oversized presentation must be rejected".into());
    };
    assert!(
        matches!(
            err,
            GatewayError::PayloadTooLarge {
                max_bytes: MAX_PRESENTATION_BYTES
            }
        ),
        "unexpected: {err}"
    );

    // 3. Mock server: chunked response without Content-Length exceeding MAX_PRESENTATION_BYTES.
    let mut chunked_resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {PRESENTATION_MIME}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
    )
    .into_bytes();
    let chunk = vec![b'a'; 64 * 1024];
    for _ in 0..5 {
        chunked_resp.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
        chunked_resp.extend_from_slice(&chunk);
        chunked_resp.extend_from_slice(b"\r\n");
    }
    chunked_resp.extend_from_slice(b"0\r\n\r\n");
    let chunked_url = spawn_mock_blob_server(chunked_resp).await?;
    let mut chunked_cfg = ClientConfig::new(chunked_url, TOKEN_FULL);
    chunked_cfg.presentation_formats = PresentationFormats::try_from_formats(["json-render"])?;
    let chunked_client = OMachineClient::new(chunked_cfg)?;
    let Err(err) = chunked_client
        .blobs()
        .download_presentation(&oversized_ref)
        .await
    else {
        return Err("oversized chunked presentation must be aborted".into());
    };
    assert!(
        matches!(
            err,
            GatewayError::PayloadTooLarge {
                max_bytes: MAX_PRESENTATION_BYTES
            }
        ),
        "unexpected: {err}"
    );

    // 4. Mock server: tampered content (valid JSON + MIME, wrong SHA-256 digest).
    let tampered_resp = [
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {PRESENTATION_MIME}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            doc_bytes.len()
        )
        .into_bytes(),
        doc_bytes.to_vec(),
    ]
    .concat();
    let tampered_url = spawn_mock_blob_server(tampered_resp).await?;
    let tampered_client = OMachineClient::new(ClientConfig::new(tampered_url, TOKEN_FULL))?;
    let expected_different_ref = Presentation {
        version: 1,
        format: "json-render".into(),
        blob_id: BlobId::from_content(b"different content"),
    };
    let Err(err) = tampered_client
        .blobs()
        .download_presentation(&expected_different_ref)
        .await
    else {
        return Err("tampered presentation bytes must fail digest verification".into());
    };
    assert!(matches!(err, GatewayError::Codec(_)), "unexpected: {err}");
    Ok(())
}

#[tokio::test]
async fn bot_spawn_patch_and_close_project_anchors_per_reader() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let rich = reader(&rig, TOKEN_FULL, "json-render")?;
    let legacy = rig.client(TOKEN_FULL)?;
    let reference = rich.blobs().upload_presentation(&document()).await?;
    let initial_parts = vec![Part::text("Initial task"), reference.clone().into_part()];

    let mut turns = rich
        .connect_signals(SignalFilter::topics([SignalTopic::Turns]))
        .await?;

    let spawned_legacy = legacy
        .bots()
        .spawn(&BotSpawnRequest::new("proj-a", "Role A").with_parts(initial_parts.clone()))
        .await?;
    if let Some(anchor) = &spawned_legacy.anchor {
        assert_eq!(Presentation::from_message(&anchor.parts)?, None);
    }
    let _ = timeout_op("bot A turn", turns.recv())
        .await?
        .ok_or("closed")??;

    let spawned_rich = rich
        .bots()
        .spawn(&BotSpawnRequest::new("proj-b", "Role B").with_parts(initial_parts))
        .await?;
    if let Some(anchor) = &spawned_rich.anchor {
        assert_eq!(
            Presentation::from_message(&anchor.parts)?,
            Some(reference.clone())
        );
    }
    let _ = timeout_op("bot B turn", turns.recv())
        .await?
        .ok_or("closed")??;

    let legacy_patched = legacy
        .bots()
        .patch(
            &spawned_legacy.id,
            &BotPatch {
                role: Some("Role A updated".to_owned()),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(
        Presentation::from_message(&legacy_patched.anchor.ok_or("missing anchor")?.parts)?,
        None
    );

    let rich_patched = rich
        .bots()
        .patch(
            &spawned_rich.id,
            &BotPatch {
                role: Some("Role B updated".to_owned()),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(
        Presentation::from_message(&rich_patched.anchor.ok_or("missing anchor")?.parts)?,
        Some(reference.clone())
    );

    let legacy_closed = legacy.bots().close(&spawned_legacy.id).await?;
    assert_eq!(
        Presentation::from_message(&legacy_closed.anchor.ok_or("missing anchor")?.parts)?,
        None
    );

    let rich_closed = rich.bots().close(&spawned_rich.id).await?;
    assert_eq!(
        Presentation::from_message(&rich_closed.anchor.ok_or("missing anchor")?.parts)?,
        Some(reference)
    );
    Ok(())
}
