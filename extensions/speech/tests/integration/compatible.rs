// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Drive the shipped Control handler against a real loopback HTTP server.
//! The fixture accepts only the two `OpenAI` audio paths below a custom prefix.

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
    routing::post,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use om_ext_speech::{SpeechService, wave};
use proto::{ExtensionConfigSnapshot, SourceId, actor::Actor, event::Source};
use serde_json::{Value, json};
use tokio::{net::TcpListener, sync::mpsc, task::JoinHandle};

use super::TestResult;

struct Fixture {
    service: SpeechService,
    snapshot: ExtensionConfigSnapshot,
    actor: Actor,
    requests: mpsc::UnboundedReceiver<Bytes>,
    server: JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Fixture {
    async fn start() -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}/studio/v1", listener.local_addr()?);
        let (tx, requests) = mpsc::unbounded_channel();
        let app = Router::new()
            .route("/studio/v1/audio/{operation}", post(respond))
            .with_state(tx);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let mut snapshot = ExtensionConfigSnapshot::default();
        snapshot.revision = 5;
        for direction in ["recognition", "synthesis"] {
            snapshot
                .values
                .insert(format!("{direction}_provider"), json!("openai-compatible"));
            snapshot.values.insert(
                format!("{direction}_model"),
                json!(format!("{direction}-test")),
            );
            snapshot
                .values
                .insert(format!("{direction}_base_url"), json!(base));
        }
        snapshot
            .values
            .insert("voices".into(), json!(["local speaker", "second"]));
        snapshot
            .values
            .insert("synthesis_speed".into(), json!(1.15));
        snapshot
            .secrets
            .insert("api_key".into(), "dashscope-only".into());
        Ok(Self {
            service: SpeechService::new(Source::new(SourceId::new("ext:lab")?, "extension"))
                .map_err(|e| e.message)?,
            snapshot,
            actor: Actor::Control {
                source_id: SourceId::new("cli:fixture")?,
            },
            requests,
            server,
        })
    }

    async fn call(&self, action: &str, payload: Value) -> Result<Value, String> {
        self.service
            .handle_control("lab", action, payload, Some(&self.actor), &self.snapshot)
            .await
            .map_err(|e| {
                assert!(!e.message.contains("private"));
                assert!(!e.message.contains("127.0.0.1"));
                e.code
            })
    }
}

async fn respond(
    State(tx): State<mpsc::UnboundedSender<Bytes>>,
    Path(operation): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if headers.contains_key(header::AUTHORIZATION) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(mime) = headers[header::CONTENT_TYPE].to_str() else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let _ = tx.send(body.clone());
    if operation == "transcriptions" && mime.starts_with("multipart/form-data; boundary=") {
        return Json(json!({"text":"   Hello, 你好。   "})).into_response();
    }
    if operation != "speech" || mime != "application/json" {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Ok(payload) = serde_json::from_slice::<Value>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    match payload["model"].as_str() {
        Some("denied") => (StatusCode::UNAUTHORIZED, "private").into_response(),
        Some("limited") => (StatusCode::TOO_MANY_REQUESTS, "private").into_response(),
        Some("redirect") => Redirect::temporary("/studio/v1/audio/another").into_response(),
        Some("huge") => vec![0;wave::MAX_PLAYBACK_BYTES+1].into_response(),
        Some("bad") => "private".into_response(),
        _ => ([("content-type", "audio/wav")],
            b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\xc0\x5d\0\0\x80\xbb\0\0\x02\0\x10\0data\x02\0\0\0\x10\0".as_slice()).into_response(),
    }
}

#[tokio::test]
async fn recognition_uploads_a_real_wave_even_with_invalid_synthesis() -> TestResult {
    let mut fixture = Fixture::start().await?;
    fixture.snapshot.values.insert("voice".into(), json!("\n"));
    let status = fixture.call("status", json!({})).await?;
    assert_eq!(status["synthesis_state"], "invalid_configuration");
    assert_eq!(status["recognition_state"], "configured");
    assert_eq!(status["configured"], false);
    let mut input = vec![1; wave::HEADER_BYTES + 3200];
    wave::finalize_capture(&mut input)?;
    let reply = fixture
        .call("recognize", json!({"wave_base64":STANDARD.encode(&input)}))
        .await?;
    assert_eq!(reply["text"], "Hello, 你好。");
    let body = fixture.requests.try_recv()?;
    assert!(body.windows(input.len()).any(|chunk| chunk == input));
    let form = String::from_utf8_lossy(&body);
    assert!(form.contains("name=\"model\"\r\n\r\nrecognition-test"));
    assert!(form.contains("name=\"file\"; filename=\"utterance.wav\""));
    assert!(form.contains("audio/wav"));
    Ok(())
}

#[tokio::test]
async fn preview_is_temporary_and_parts_keep_the_original_model_voice_and_speed() -> TestResult {
    let mut fixture = Fixture::start().await?;
    fixture
        .snapshot
        .values
        .insert("recognition_provider".into(), json!("disabled"));
    let initial = fixture.call("status", json!({})).await?;
    assert_eq!(initial["recognition_state"], "disabled");
    assert_eq!(initial["synthesis_state"], "configured");
    let preview = fixture
        .call(
            "preview",
            json!({"language":"zh-Hans","voice":"second","synthesis_speed":0.85,"revision":5}),
        )
        .await?;
    assert_eq!(preview["voice"], "second");
    let request: Value = serde_json::from_slice(&fixture.requests.try_recv()?)?;
    assert_eq!(request["voice"], "second");
    assert_eq!(request["speed"], 0.85);
    assert!(
        request["input"]
            .as_str()
            .is_some_and(|s| s.contains("你好"))
    );
    assert_eq!(fixture.call("status", json!({})).await?, initial);
    for index in 0..2 {
        if index == 1 {
            fixture.snapshot.revision += 1;
            fixture
                .snapshot
                .values
                .insert("voice".into(), json!("second"));
            fixture
                .snapshot
                .values
                .insert("synthesis_model".into(), json!("new"));
            fixture
                .snapshot
                .values
                .insert("synthesis_speed".into(), json!(2.0));
        }
        let audio = fixture
            .call(
                "synthesize",
                json!({"text":"shared","revision":5,
            "reading":{"id":"0123456789abcdef0123456789abcdef","index":index,"count":2}}),
            )
            .await?;
        assert_eq!(audio["revision"], 5);
        wave::check_playback(&STANDARD.decode(audio["wave_base64"].as_str().ok_or("no audio")?)?)?;
        let body: Value = serde_json::from_slice(&fixture.requests.try_recv()?)?;
        assert_eq!(
            body,
            json!({"model":"synthesis-test","voice":"local speaker","input":"shared","response_format":"wav","speed":1.15})
        );
    }
    for (revision, speed, code) in [(5, 1.0, "revision_changed"), (6, 4.01, "invalid_argument")] {
        let request = json!({
            "language": "en", "voice": "second", "synthesis_speed": speed, "revision": revision
        });
        let result = fixture.call("preview", request).await;
        assert_eq!(result, Err(code.into()));
    }
    assert!(fixture.requests.try_recv().is_err());
    Ok(())
}

#[tokio::test]
async fn upstream_errors_are_bounded_redacted_and_never_redirected() -> TestResult {
    let mut fixture = Fixture::start().await?;
    for (model, code) in [
        ("denied", "provider_access"),
        ("limited", "provider_limited"),
        ("huge", "invalid_speech_response"),
        ("bad", "invalid_speech_response"),
        ("redirect", "temporarily_unavailable"),
    ] {
        fixture
            .snapshot
            .values
            .insert("synthesis_model".into(), json!(model));
        let result = fixture
            .call("synthesize", json!({"text":"private","revision":5}))
            .await;
        assert_eq!(result, Err(code.into()));
        fixture.requests.try_recv()?;
        assert!(fixture.requests.try_recv().is_err());
    }
    Ok(())
}

#[tokio::test]
async fn a_changed_revision_cannot_redirect_later_dictation_parts() -> TestResult {
    let mut fixture = Fixture::start().await?;
    let mut wave = vec![1; wave::HEADER_BYTES + 3200];
    wave::finalize_capture(&mut wave)?;
    let part = json!({"wave_base64":STANDARD.encode(&wave), "revision":5});
    let action = om_ext_speech::RECOGNIZE_PART;
    assert_eq!(
        fixture.call(action, part.clone()).await?["text"],
        "Hello, 你好。"
    );
    fixture.requests.try_recv()?;
    fixture.snapshot.revision = 6;
    assert_eq!(
        fixture.call(action, part.clone()).await,
        Err("revision_changed".into())
    );
    assert!(
        fixture
            .call(action, json!({"wave_base64":part["wave_base64"]}))
            .await
            .is_err()
    );
    assert!(fixture.call("recognize", part).await.is_err());
    assert!(fixture.requests.try_recv().is_err());
    Ok(())
}
