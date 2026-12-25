// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use axum::{Json, Router, routing::post};
use om_ext_speech::{PreviewLanguage, SpeechClient, SpeechService};
use proto::{ExtensionConfigSnapshot, SourceId, actor::Actor, event::Source};
use sdk::{ClientConfig, GatewayError, OMachineClient};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use super::TestResult;

#[tokio::test]
async fn third_party_status_is_bounded_and_a_preview_cannot_substitute_another_voice() -> TestResult
{
    let actor = Actor::Control {
        source_id: SourceId::new("cli:client")?,
    };
    let speech = SpeechService::new(Source::new(SourceId::new("ext:lab")?, "extension"))
        .map_err(|error| error.message)?;
    let status = speech
        .handle_control(
            "lab",
            "status",
            json!({}),
            Some(&actor),
            &ExtensionConfigSnapshot::default(),
        )
        .await
        .map_err(|error| error.message)?;
    let router = Router::new().route("/v1/control", post(move |Json(request): Json<Value>| {
        let mut payload = status.clone();
        async move {
            match request["op"].as_str() {
                Some("lab.status") => payload["future_property"] = json!(true),
                Some("untranslated.status") => {
                    if let Some(fields) = payload.as_object_mut() {
                        fields.remove("voice_labels");
                    }
                }
                Some("contradictory.status") => payload["configured"] = json!(true),
                Some("repeated.status") => payload["voices"] = json!(["Cherry", "Cherry"]),
                Some("foreign.status") => payload["voice"] = json!("Other"),
                Some("rate.status") => payload["synthesis_speed"] = json!(9),
                Some("large.status") => payload["voices"] = json!(
                    (0..66).map(|id| format!("id-{id}")).collect::<Vec<_>>()
                ),
                Some("long.status") => payload["voice_labels"]["zh-Hans"]["Cherry"] = json!("X".repeat(129)),
                Some("url.status") => payload["recognition_model"] = json!("https://example.invalid/model"),
                Some("lab.preview") => {
                    assert_eq!(request["payload"], json!({
                        "voice":"Cherry", "revision":12, "language":"zh-Hans", "synthesis_speed":1.25
                    }));
                    payload = json!({"revision":12, "voice":"Other", "wave_base64":""});
                }
                _ => return Json(json!({"ok": false})),
            }
            Json(json!({"ok": true, "payload": payload}))
        }
    }));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let client = OMachineClient::new(ClientConfig::new(endpoint, "test-fixture"))?;
    let service = SpeechClient::new(&client, "lab")?;
    assert_eq!(service.status().await?.voice, "Cherry");
    assert!(
        SpeechClient::new(&client, "untranslated")?
            .status()
            .await?
            .voice_labels
            .is_empty()
    );
    for name in [
        "repeated",
        "foreign",
        "large",
        "long",
        "rate",
        "url",
        "contradictory",
    ] {
        assert!(
            matches!(
                SpeechClient::new(&client, name)?.status().await,
                Err(GatewayError::Codec(_))
            ),
            "{name}"
        );
    }
    let preview = service
        .preview(
            "Cherry".into(),
            PreviewLanguage::SimplifiedChinese,
            12,
            Some(1.25),
        )
        .await;
    assert!(
        matches!(preview, Err(GatewayError::Codec(reason)) if reason == "speech preview changed")
    );
    server.abort();
    Ok(())
}

fn reading_control_reply(wave: &str, request: &Value) -> Value {
    let input = &request["payload"];
    let op = request["op"].as_str().unwrap_or_default();
    let second_block = input["block"] == 1;
    let second_part = input["reading"]["index"] == 1;
    let mut payload = json!({
        "voice":"Original", "revision":12, "wave_base64":wave, "more": !second_block
    });
    if op.ends_with(".synthesize") {
        assert_eq!(input["revision"], 12);
        assert!(input.get("block").is_none());
        payload.as_object_mut().map(|fields| fields.remove("more"));
        if op == "whole-voice.synthesize" && second_part {
            payload["voice"] = json!("Changed");
        }
    } else {
        assert!(op.ends_with(".synthesize_next"));
        if second_block {
            assert_eq!(input["revision"], 12);
            assert!(input.get("text").is_none());
            match op {
                "voice.synthesize_next" => payload["voice"] = json!("Changed"),
                "revision.synthesize_next" => payload["revision"] = json!(15),
                "cancelled.synthesize_next" => return json!({"ok": false}),
                _ => {}
            }
        } else {
            assert_eq!(input["block"], 0);
            assert_eq!(input["text"], "Hello");
            assert!(input.get("revision").is_none());
        }
    }
    json!({"ok": true, "payload": payload})
}

#[tokio::test]
async fn reading_pins_identity_and_retires_after_an_uncertain_response() -> TestResult {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use om_ext_speech::{ReadingMode, SpeechReader};

    assert!(matches!(
        SpeechReader::new(
            "bad namespace".into(),
            "b".repeat(32),
            vec!["Hello".into()],
            ReadingMode::Progressive,
        ),
        Err(GatewayError::Codec(_))
    ));

    let wave = STANDARD.encode(
        b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\xc0\x5d\0\0\x80\xbb\0\0\x02\0\x10\0data\x02\0\0\0\x10\0",
    );
    let router = Router::new().route(
        "/v1/control",
        post(move |Json(request): Json<Value>| {
            let wave = wave.clone();
            async move { Json(reading_control_reply(&wave, &request)) }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let client = OMachineClient::new(ClientConfig::new(endpoint, "test-fixture"))?;
    for name in [
        "original",
        "whole-voice",
        "progressive",
        "voice",
        "revision",
        "cancelled",
    ] {
        let (parts, mode) = match name {
            "original" => (
                vec!["Hello".into()],
                ReadingMode::WholeParts { revision: 12 },
            ),
            "whole-voice" => (
                vec!["Hello".into(), "World".into()],
                ReadingMode::WholeParts { revision: 12 },
            ),
            _ => (vec!["Hello".into()], ReadingMode::Progressive),
        };
        let mut reader = SpeechReader::new(name.into(), "b".repeat(32), parts, mode)?;
        assert!(!reader.is_finished());
        assert!(reader.next_wave(&client).await?.is_some());
        let second = reader.next_wave(&client).await;
        match name {
            "original" => {
                assert!(second?.is_none());
                assert!(reader.is_finished());
                assert!(reader.next_wave(&client).await?.is_none());
            }
            "progressive" => {
                assert!(second?.is_some());
                assert!(reader.is_finished());
                assert!(reader.next_wave(&client).await?.is_none());
            }
            _ => {
                assert!(second.is_err());
                assert!(!reader.is_finished());
                assert!(matches!(
                    reader.next_wave(&client).await,
                    Err(GatewayError::Codec(_))
                ));
            }
        }
    }
    server.abort();
    Ok(())
}

#[tokio::test]
async fn cancelled_reading_pull_retires_reader_instead_of_finishing() -> TestResult {
    use om_ext_speech::{ReadingMode, SpeechReader};
    use std::sync::{Arc, Mutex};
    use tokio::sync::{Notify, oneshot};

    let (entered_tx, entered_rx) = oneshot::channel::<()>();
    let entered_tx = Arc::new(Mutex::new(Some(entered_tx)));
    let release = Arc::new(Notify::new());
    let release_server = release.clone();
    let router = Router::new().route(
        "/v1/control",
        post(move || {
            let entered_tx = entered_tx.clone();
            let release = release_server.clone();
            async move {
                if let Ok(mut slot) = entered_tx.lock()
                    && let Some(tx) = slot.take()
                {
                    let _ = tx.send(());
                }
                release.notified().await;
                Json(json!({"ok": false}))
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let client = OMachineClient::new(ClientConfig::new(endpoint, "test-fixture"))?;

    let mut reader = SpeechReader::new(
        "hanging".into(),
        "c".repeat(32),
        vec!["Hello".into()],
        ReadingMode::Progressive,
    )?;
    {
        let pull = reader.next_wave(&client);
        tokio::pin!(pull);
        tokio::select! {
            _ = &mut pull => return Err("hanging request unexpectedly finished".into()),
            _ = entered_rx => {}
        }
    }
    release.notify_waiters();
    assert!(!reader.is_finished());
    assert!(matches!(
        reader.next_wave(&client).await,
        Err(GatewayError::Codec(_))
    ));
    server.abort();
    Ok(())
}

#[tokio::test]
async fn recognize_part_enforces_revision_against_speech_service_host() -> TestResult {
    use std::sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    };

    let provider_hits = Arc::new(AtomicUsize::new(0));
    let provider_hits_route = provider_hits.clone();
    let provider_router = Router::new().route(
        "/v1/audio/transcriptions",
        post(move || {
            provider_hits_route.fetch_add(1, Ordering::SeqCst);
            async move { Json(json!({"text": "pinned part"})) }
        }),
    );
    let provider_listener = TcpListener::bind("127.0.0.1:0").await?;
    let provider_base = format!("http://{}/v1", provider_listener.local_addr()?);
    let provider_server =
        tokio::spawn(async move { axum::serve(provider_listener, provider_router).await });

    let speech = Arc::new(
        SpeechService::new(Source::new(SourceId::new("ext:lab")?, "extension"))
            .map_err(|error| error.message)?,
    );
    let actor = Actor::Control {
        source_id: SourceId::new("cli:client")?,
    };
    let loaded_revision = Arc::new(AtomicU64::new(7));
    let loaded_revision_route = loaded_revision.clone();
    let mut base_config = ExtensionConfigSnapshot::default();
    base_config
        .values
        .insert("recognition_provider".into(), json!("openai-compatible"));
    base_config
        .values
        .insert("recognition_model".into(), json!("whisper-test"));
    base_config
        .values
        .insert("recognition_base_url".into(), json!(provider_base));
    let base_config = Arc::new(base_config);

    let gateway_router = Router::new().route(
        "/v1/control",
        post(move |Json(request): Json<Value>| {
            let speech = speech.clone();
            let actor = actor.clone();
            let loaded_revision = loaded_revision_route.clone();
            let base_config = base_config.clone();
            async move {
                let op = request["op"].as_str().unwrap_or_default();
                let Some((namespace, action)) = op.split_once('.') else {
                    return Json(json!({"ok": false, "payload": {"code": "not_found"}}));
                };
                let mut config = (*base_config).clone();
                config.revision = loaded_revision.load(Ordering::SeqCst);
                match speech
                    .handle_control(
                        namespace,
                        action,
                        request["payload"].clone(),
                        Some(&actor),
                        &config,
                    )
                    .await
                {
                    Ok(payload) => Json(json!({"ok": true, "payload": payload})),
                    Err(error) => Json(json!({
                        "ok": false,
                        "payload": {"code": error.code, "message": error.message}
                    })),
                }
            }
        }),
    );
    let gateway_listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", gateway_listener.local_addr()?);
    let gateway_server =
        tokio::spawn(async move { axum::serve(gateway_listener, gateway_router).await });

    let client = OMachineClient::new(ClientConfig::new(endpoint, "test-fixture"))?;
    let service = SpeechClient::new(&client, "lab")?;
    let mut capture = vec![1_u8; om_ext_speech::wave::HEADER_BYTES + 3200];
    om_ext_speech::wave::finalize_capture(&mut capture)?;

    assert_eq!(service.recognize_part(&capture, 7).await?, "pinned part");
    assert_eq!(provider_hits.load(Ordering::SeqCst), 1);

    loaded_revision.store(8, Ordering::SeqCst);
    let stale = service.recognize_part(&capture, 7).await;
    assert!(
        matches!(stale, Err(GatewayError::Control { ref code, .. }) if code == "revision_changed"),
        "expected revision_changed, got {stale:?}"
    );
    assert_eq!(provider_hits.load(Ordering::SeqCst), 1);

    gateway_server.abort();
    provider_server.abort();
    Ok(())
}
