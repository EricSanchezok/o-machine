// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

mod client;
mod compatible;
mod progressive;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use om_ext_speech::{SpeechService, wave};
use proto::{ExtensionConfigSnapshot, SourceId, actor::Actor, event::Source};
use serde_json::{Value, json};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// This opt-in check uses synthetic phrases only. Inject a scoped provider credential
/// into this test process. No media, signed URL, response body or credential is logged.
fn cloud_fixture() -> TestResult<(SpeechService, Actor, ExtensionConfigSnapshot)> {
    let key = std::env::var("DASHSCOPE_API_KEY").map_err(|_| "missing provider credential")?;
    let service = SpeechService::new(Source::new(SourceId::new("ext:spoken")?, "extension"))
        .map_err(|e| e.message)?;
    let actor = Actor::Control {
        source_id: SourceId::new("cli:speech-test")?,
    };
    let mut config = ExtensionConfigSnapshot::default();
    config.secrets.insert("api_key".into(), key);
    Ok((service, actor, config))
}

#[tokio::test]
#[ignore = "requires an injected DashScope test credential and network access"]
async fn mandarin_and_english_round_trip() -> TestResult {
    let (service, actor, mut config) = cloud_fixture()?;
    for (voice, phrase, keyword) in [
        ("Cherry", "你好，今天是星期五，明天休息。", "星期五"),
        ("Ethan", "We will meet at the library on Friday.", "friday"),
    ] {
        config.revision += 1;
        config.values.insert("voice".into(), json!(voice));
        let revision = config.revision;
        let reading_id = format!("{revision:032x}");
        let started = std::time::Instant::now();
        let audio = service
            .handle_control(
                "spoken",
                "synthesize",
                json!({"text":phrase,"revision":revision,
                    "reading":{"id":reading_id,"index":0,"count":2}}),
                Some(&actor),
                &config,
            )
            .await
            .map_err(|e| e.message)?;
        assert_eq!(audio["voice"], voice);
        let bytes = STANDARD.decode(audio["wave_base64"].as_str().ok_or("no WAVE data")?)?;
        wave::check_playback(&bytes)?;
        let elapsed = started.elapsed();
        let captured = resample_as_capture(&bytes)?;
        let recognition = std::time::Instant::now();
        let transcript: Value = service
            .handle_control(
                "spoken",
                "recognize",
                json!({"wave_base64":STANDARD.encode(captured)}),
                Some(&actor),
                &config,
            )
            .await
            .map_err(|e| e.message)?;
        let text = transcript["text"].as_str().ok_or("no transcript")?;
        assert!(
            text.to_lowercase().contains(keyword),
            "expected keyword missing"
        );
        let recognition_time = recognition.elapsed();
        // A different current voice must not change this reading's last part.
        config.revision += 1;
        config.values.insert(
            "voice".into(),
            json!(if voice == "Ethan" { "Cherry" } else { "Ethan" }),
        );
        let last = service
            .handle_control(
                "spoken",
                "synthesize",
                json!({"text":"Thank you.","revision":revision,
                    "reading":{"id":reading_id,"index":1,"count":2}}),
                Some(&actor),
                &config,
            )
            .await
            .map_err(|e| e.message)?;
        assert_eq!(last["voice"], voice);
        assert_eq!(last["revision"], revision);
        wave::check_playback(
            &STANDARD.decode(last["wave_base64"].as_str().ok_or("no last part")?)?,
        )?;
        eprintln!(
            "{voice} validated, PCM bytes {}, synthesis {elapsed:?}, recognition {:?}",
            bytes.len() - 44,
            recognition_time
        );
    }
    Ok(())
}

// Convert each three source samples into two input samples. This fixture is never used in the app.
fn resample_as_capture(source: &[u8]) -> TestResult<Vec<u8>> {
    let mut capture = source[..44].to_vec();
    for block in source[44..].as_chunks::<6>().0 {
        capture.extend_from_slice(&block[..2]);
        let left = i16::from_le_bytes([block[2], block[3]]);
        let right = i16::from_le_bytes([block[4], block[5]]);
        capture.extend_from_slice(&left.midpoint(right).to_le_bytes());
    }
    let length = u32::try_from(capture.len())?;
    capture[4..8].copy_from_slice(&(length - 8).to_le_bytes());
    capture[24..28].copy_from_slice(&wave::CAPTURE_RATE.to_le_bytes());
    capture[28..32].copy_from_slice(&(2 * wave::CAPTURE_RATE).to_le_bytes());
    capture[40..44].copy_from_slice(&(length - 44).to_le_bytes());
    Ok(capture)
}
