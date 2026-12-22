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

#[tokio::test]
async fn reading_pins_identity_and_retires_after_an_uncertain_response() -> TestResult {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use om_ext_speech::{ReadingMode, SpeechReader};

    let wave = STANDARD.encode(
        b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\xc0\x5d\0\0\x80\xbb\0\0\x02\0\x10\0data\x02\0\0\0\x10\0",
    );
    let router = Router::new().route(
        "/v1/control",
        post(move |Json(request): Json<Value>| {
            let wave = wave.clone();
            async move {
                let input = &request["payload"];
                let op = request["op"].as_str().unwrap_or_default();
                let second = input["block"] == 1;
                let mut payload = json!({
                    "voice":"Original", "revision":12, "wave_base64":wave, "more": !second
                });
                if op == "original.synthesize" {
                    assert_eq!(input["revision"], 12);
                    assert_eq!(input["text"], "Hello");
                    assert!(input.get("block").is_none());
                    payload.as_object_mut().map(|fields| fields.remove("more"));
                } else {
                    assert!(op.ends_with(".synthesize_next"));
                    if second {
                        assert_eq!(input["revision"], 12);
                        assert!(input.get("text").is_none());
                        match op {
                            "voice.synthesize_next" => payload["voice"] = json!("Changed"),
                            "revision.synthesize_next" => payload["revision"] = json!(15),
                            "cancelled.synthesize_next" => return Json(json!({"ok": false})),
                            _ => {}
                        }
                    } else {
                        assert_eq!(input["block"], 0);
                        assert_eq!(input["text"], "Hello");
                        assert!(input.get("revision").is_none());
                    }
                }
                Json(json!({"ok": true, "payload":payload}))
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let client = OMachineClient::new(ClientConfig::new(endpoint, "test-fixture"))?;
    for name in ["original", "progressive", "voice", "revision", "cancelled"] {
        let mode = if name == "original" {
            ReadingMode::WholeParts { revision: 12 }
        } else {
            ReadingMode::Progressive
        };
        let mut reader =
            SpeechReader::new(name.into(), "b".repeat(32), vec!["Hello".into()], mode)?;
        assert!(reader.next_wave(&client).await?.is_some());
        let second = reader.next_wave(&client).await;
        match name {
            "original" => assert!(second?.is_none()),
            "progressive" => assert!(second?.is_some()),
            _ => assert!(second.is_err()),
        }
        assert!(reader.next_wave(&client).await?.is_none());
    }
    server.abort();
    Ok(())
}
