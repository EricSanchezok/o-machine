// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

mod configuration;
mod dashscope_events;
mod provider_and_wave;
mod readings;

use om_ext_speech::{SpeechService, wave};
use proto::{ExtensionConfigSnapshot, ExtensionManifest, SourceId, actor::Actor, event::Source};
use serde_json::json;
type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn installed_instance_uses_its_own_namespace() -> TestResult {
    let manifest: ExtensionManifest = toml::from_str(include_str!("../../extension.toml"))?;
    manifest.validate()?;
    let service = SpeechService::new(Source::new(SourceId::new("ext:studio-voice")?, "extension"))
        .map_err(|e| e.message)?;
    let registration = service.registration();
    assert_eq!(registration.control_services[0].namespace, "studio-voice");
    let actions = &registration.control_services[0].actions;
    let advertised = |name: &str| actions.iter().any(|action| action.name == name);
    assert!(om_ext_speech::ACTIONS.into_iter().all(advertised));
    assert!(advertised(om_ext_speech::SYNTHESIZE_NEXT));
    assert!(advertised(om_ext_speech::RECOGNIZE_PART));
    Ok(())
}

#[tokio::test]
async fn only_authenticated_control_can_read_redacted_status() -> TestResult {
    let service = SpeechService::new(Source::new(SourceId::new("ext:speech")?, "extension"))
        .map_err(|e| e.message)?;
    let actor = Actor::Control {
        source_id: SourceId::new("cli:test")?,
    };
    let mut config = ExtensionConfigSnapshot::default();
    assert!(
        service
            .handle_control("speech", "status", json!({}), None, &config)
            .await
            .is_err()
    );
    assert!(
        service
            .handle_control(
                "speech",
                "status",
                json!({}),
                Some(&Actor::Foreground),
                &config
            )
            .await
            .is_err()
    );
    assert!(
        service
            .handle_control("other", "status", json!({}), Some(&actor), &config)
            .await
            .is_err()
    );
    config
        .secrets
        .insert("api_key".into(), "redaction-canary".into());
    config.values.insert("voice".into(), json!("Ethan"));
    config.revision = 12;
    let reply = service
        .handle_control("speech", "status", json!({}), Some(&actor), &config)
        .await
        .map_err(|e| e.message)?;
    assert_eq!(reply["voice"], "Ethan");
    assert_eq!(reply["revision"], 12);
    assert!(!reply.to_string().contains("redaction-canary"));
    for (action, payload) in [
        ("recognize", json!({"wave_base64":"AA=="})),
        ("synthesize", json!({"text":"  ", "revision":12})),
        ("synthesize", json!({"text":"a".repeat(121), "revision":12})),
        (
            "synthesize",
            json!({"text":"test", "revision":12,"voice":"Cherry"}),
        ),
        ("synthesize", json!({"text":"test", "revision":11})),
        ("preview", json!({"voice":"unknown", "language":"en"})),
        (
            "preview",
            json!({"voice":"Ethan","language":"en","text":"arbitrary"}),
        ),
    ] {
        let error = service
            .handle_control("speech", action, payload, Some(&actor), &config)
            .await
            .err()
            .ok_or("invalid request accepted")?;
        assert!(matches!(
            error.code.as_str(),
            "invalid_argument" | "revision_changed"
        ));
        assert!(!error.message.contains("redaction-canary"));
    }
    Ok(())
}

#[test]
fn streaming_size_sentinels_are_normalized_only_on_download() -> TestResult {
    let mut bytes = b"RIFF\xff\xff\xff\x7fWAVEfmt \x10\0\0\0\x01\0\x01\0\xc0\x5d\0\0\x80\xbb\0\0\x02\0\x10\0data\x9a\xff\xff\x7f\x10\0".to_vec();
    assert!(wave::check_playback(&bytes).is_err());
    let fixed = wave::normalize_download(&bytes)?;
    wave::check_playback(&fixed)?;
    assert_eq!(fixed[40..44], 2_u32.to_le_bytes());
    for i in 0..fixed.len() {
        assert!(wave::normalize_download(&fixed[..i]).is_err());
    }
    bytes[22] = 2;
    assert!(wave::normalize_download(&bytes).is_err());
    Ok(())
}
