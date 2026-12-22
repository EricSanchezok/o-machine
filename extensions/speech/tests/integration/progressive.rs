// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::{
    convert::Infallible,
    time::{Duration, Instant},
};

use axum::{Router, body::Body, routing::post};
use futures_util::{StreamExt, stream};
use om_ext_speech::SpeechService;
use proto::{ExtensionConfigSnapshot, SourceId, actor::Actor, event::Source};
use tokio::{
    net::TcpListener,
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::timeout,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use om_ext_speech::{MAX_BLOCKS_PER_PART, SYNTHESIZE_NEXT, wave};
use serde_json::{Value, json};

use super::{TestResult, cloud_fixture};

fn request(id: usize, block: usize, revision: u64) -> Value {
    let mut payload = json!({
        "reading": {"id":format!("{id:032x}"), "index":0, "count":1},
        "block": block,
        "revision": revision,
    });
    if block == 0 {
        payload["text"] = json!("Progressive playback.");
    }
    payload
}

fn audio(response: &Value) -> TestResult<Vec<u8>> {
    let bytes = STANDARD.decode(response["wave_base64"].as_str().ok_or("missing WAVE")?)?;
    wave::check_playback(&bytes)?;
    Ok(bytes)
}

#[tokio::test]
#[ignore = "requires an injected DashScope test credential and network access"]
async fn progressive_mandarin_and_english() -> TestResult {
    let (service, actor, mut config) = cloud_fixture()?;
    for (id, voice, text) in [
        (1, "Cherry", "你好，今天是星期五，明天休息。"),
        (2, "Ethan", "We will meet at the library on Friday."),
        (
            3,
            "Cherry",
            "这是一条语音合成延迟测试，先播报今天的天气，然后告诉我应该几点出门，路上还有哪些要准备的事情。",
        ),
    ] {
        config.revision += 1;
        config.values.insert("voice".into(), json!(voice));
        let started = Instant::now();
        let mut first = Duration::ZERO;
        let mut blocks = 0;
        let mut samples = 0;
        loop {
            assert!(blocks < MAX_BLOCKS_PER_PART);
            let mut payload = request(id, blocks, config.revision);
            if blocks == 0 {
                payload["text"] = json!(text);
            }
            let response = service
                .handle_control("spoken", SYNTHESIZE_NEXT, payload, Some(&actor), &config)
                .await
                .map_err(|e| e.message)?;
            assert_eq!(response["voice"], voice);
            assert_eq!(response["revision"], config.revision);
            let bytes = audio(&response)?;
            if blocks == 0 {
                first = started.elapsed();
            }
            samples += (bytes.len() - wave::HEADER_BYTES) / 2;
            blocks += 1;
            if response["more"] == false {
                break;
            }
        }
        assert!(blocks > 1 && samples > wave::PLAYBACK_RATE as usize);
        assert!(samples * 2 + wave::HEADER_BYTES <= wave::MAX_PLAYBACK_BYTES);
        eprintln!(
            "{voice} {blocks} blocks, {samples} samples, first {first:?}, total {:?}",
            started.elapsed()
        );
    }
    Ok(())
}

// A provider which withholds the final samples until the client proves
// that its first block is already playable. No wall-clock timing assertion.
struct StalledProvider {
    service: SpeechService,
    config: ExtensionConfigSnapshot,
    actor: Actor,
    requests: mpsc::UnboundedReceiver<oneshot::Sender<()>>,
    server: JoinHandle<()>,
}

impl Drop for StalledProvider {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn recording() -> Vec<u8> {
    let mut wave =
        b"RIFF....WAVEfmt \x10\0\0\0\x01\0\x01\0\xc0\x5d\0\0\x80\xbb\0\0\x02\0\x10\0data...."
            .to_vec();
    wave[4..8].copy_from_slice(&96_036_u32.to_le_bytes());
    wave[40..44].copy_from_slice(&96_000_u32.to_le_bytes());
    wave.extend((0..48_000u16).flat_map(u16::to_le_bytes));
    wave
}

impl StalledProvider {
    async fn start() -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}/v1", listener.local_addr()?);
        let (tx, requests) = mpsc::unbounded_channel();
        let app = Router::new().route(
            "/v1/audio/speech",
            post(move || {
                let tx = tx.clone();
                async move {
                    let (release, gate) = oneshot::channel();
                    let _ = tx.send(release);
                    let mut first = recording();
                    let tail = first.split_off(33_333);
                    let head = stream::once(async { Ok::<_, Infallible>(first) });
                    let rest = stream::once(async {
                        let _ = gate.await;
                        Ok::<_, Infallible>(tail)
                    });
                    Body::from_stream(head.chain(rest))
                }
            }),
        );
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let mut config = ExtensionConfigSnapshot::default();
        config.revision = 5;
        for (key, value) in [
            ("synthesis_provider", json!("openai-compatible")),
            ("synthesis_base_url", json!(base)),
            ("synthesis_model", json!("test")),
            ("voices", json!(["Original", "Other"])),
        ] {
            config.values.insert(key.into(), value);
        }
        Ok(Self {
            service: SpeechService::new(Source::new(SourceId::new("ext:lab")?, "extension"))
                .map_err(|e| e.message)?,
            config,
            actor: Actor::Control {
                source_id: SourceId::new("cli:first")?,
            },
            requests,
            server,
        })
    }

    async fn pull(&self, payload: Value) -> TestResult<Value> {
        Ok(timeout(
            Duration::from_secs(2),
            self.service.handle_control(
                "lab",
                SYNTHESIZE_NEXT,
                payload,
                Some(&self.actor),
                &self.config,
            ),
        )
        .await?
        .map_err(|e| e.code)?)
    }
}

#[tokio::test]
async fn plays_before_eof_and_keeps_the_exact_samples_for_the_original_actor() -> TestResult {
    let mut fixture = StalledProvider::start().await?;
    let mut payload = request(1, 0, 5);
    payload
        .as_object_mut()
        .ok_or("missing request")?
        .remove("revision");
    let first = fixture.pull(payload).await?;
    assert_eq!(first["more"], true);
    assert_eq!(first["revision"], 5);
    let mut samples = audio(&first)?[wave::HEADER_BYTES..].to_vec();
    let gate = fixture.requests.try_recv()?;
    let other = Actor::Control {
        source_id: SourceId::new("cli:other")?,
    };
    assert!(
        fixture
            .service
            .handle_control(
                "lab",
                SYNTHESIZE_NEXT,
                request(1, 1, 5),
                Some(&other),
                &fixture.config
            )
            .await
            .is_err()
    );
    fixture.config.revision += 1;
    fixture.config.values.insert("voice".into(), json!("Other"));
    gate.send(()).map_err(|()| "provider was dropped")?;
    let mut block = 1;
    loop {
        let next = fixture.pull(request(1, block, 5)).await?;
        samples.extend_from_slice(&audio(&next)?[wave::HEADER_BYTES..]);
        assert_eq!(next["revision"], 5);
        assert_eq!(next["voice"], first["voice"]);
        if next["more"] == false {
            break;
        }
        block += 1;
    }
    assert_eq!(samples, recording()[wave::HEADER_BYTES..]);
    assert!(fixture.pull(request(1, block, 5)).await.is_err());
    assert!(fixture.requests.try_recv().is_err());
    Ok(())
}

#[tokio::test]
async fn rejects_a_skipped_or_replayed_block_and_a_changed_destination() -> TestResult {
    let mut fixture = StalledProvider::start().await?;
    for id in 0..4 {
        fixture.pull(request(id, 0, 5)).await?;
        let mut bad = request(id, 1, 5);
        match id {
            0 => bad["block"] = json!(2),
            1 => bad["revision"] = json!(4),
            2 => bad["text"] = json!("repeated"),
            _ => {
                fixture
                    .config
                    .values
                    .insert("synthesis_base_url".into(), json!("http://127.0.0.1:1/v1"));
            }
        }
        assert_eq!(
            fixture
                .pull(bad)
                .await
                .err()
                .ok_or("unexpected delivery")?
                .to_string(),
            "reading_expired"
        );
        assert!(fixture.pull(request(id, 1, 5)).await.is_err());
    }
    Ok(())
}

#[tokio::test]
async fn abandoned_streams_release_quota_without_another_pull() -> TestResult {
    let fixture = StalledProvider::start().await?;
    for id in 0..3 {
        assert_eq!(fixture.pull(request(id, 0, 5)).await?["more"], true);
    }
    assert!(fixture.pull(request(3, 0, 5)).await.is_err());
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(5)).await;
    tokio::task::yield_now().await;
    tokio::time::resume();
    assert_eq!(fixture.pull(request(4, 0, 5)).await?["more"], true);
    assert!(fixture.pull(request(1, 1, 5)).await.is_err());
    Ok(())
}
