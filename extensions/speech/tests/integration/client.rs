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
