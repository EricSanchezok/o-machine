// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use om_ext_speech::{
    INTERFACE, MAX_VOICE_BYTES, MAX_VOICE_CHOICES, SpeechService, SpeechState, SpeechStatus,
};
use proto::{ExtensionConfigSnapshot, ExtensionManifest, SourceId, actor::Actor, event::Source};
use serde_json::json;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

async fn inspect(snapshot: &ExtensionConfigSnapshot) -> TestResult<SpeechStatus> {
    let actor = Actor::Control {
        source_id: SourceId::new("cli:test")?,
    };
    let service = SpeechService::new(Source::new(SourceId::new("ext:lab")?, "extension"))
        .map_err(|e| e.message)?;
    let result = service
        .handle_control("lab", "status", json!({}), Some(&actor), snapshot)
        .await
        .map_err(|e| e.message)?;
    let raw = result.to_string();
    assert!(!raw.contains("canary") && !raw.contains("://"));
    Ok(serde_json::from_value(result)?)
}

#[tokio::test]
async fn installed_defaults_offer_suggestions_and_accept_new_voice_ids() -> TestResult {
    let manifest: ExtensionManifest = toml::from_str(include_str!("../../extension.toml"))?;
    manifest.validate()?;
    assert_eq!(
        manifest
            .contracts
            .provides
            .first()
            .ok_or("no service contract")?
            .to_string(),
        INTERFACE
    );
    let schema = manifest.config;
    let voice = schema.field("voice").ok_or("voice missing")?;
    voice.validate_value(&json!("a-new-voice"))?;
    assert_eq!(voice.max_len, Some(MAX_VOICE_BYTES));
    assert_eq!(
        schema.field("voices").ok_or("choices missing")?.max_items,
        Some(MAX_VOICE_CHOICES)
    );
    let mut snapshot = ExtensionConfigSnapshot::default();
    snapshot.values = schema
        .evaluate(&snapshot.values, &std::collections::BTreeSet::new())
        .effective_values;
    assert!(!snapshot.values.contains_key("synthesis_speed"));
    let unconfigured = inspect(&snapshot).await?;
    assert_eq!(
        unconfigured.recognition_state,
        SpeechState::MissingCredential
    );
    assert_eq!(unconfigured.synthesis_state, SpeechState::MissingCredential);
    snapshot.secrets.insert("api_key".into(), "canary".into());
    let standard = inspect(&snapshot).await?;
    assert!(standard.configured);
    assert_eq!(standard.voice, "Cherry");
    assert_eq!(standard.voice_labels["zh-Hans"]["Maia"], "四月");
    assert!(standard.voices.contains(&"Maia".to_owned()));
    assert_eq!(
        standard.voice_labels["zh-Hans"].len(),
        standard.voices.len()
    );
    assert_eq!(standard.synthesis_speed, None);
    snapshot
        .values
        .insert("voice".into(), json!("custom_版本-v2"));
    snapshot
        .values
        .insert("voices".into(), json!(["B", "B", "A"]));
    let custom = inspect(&snapshot).await?;
    assert_eq!(custom.voices, ["custom_版本-v2", "B", "A"]);
    assert!(custom.voice_labels.is_empty());
    snapshot.values.remove("voices");
    snapshot
        .values
        .insert("synthesis_model".into(), json!("custom-model"));
    let changed = inspect(&snapshot).await?;
    assert_eq!(changed.voices, ["custom_版本-v2"]);
    assert_eq!(changed.synthesis_model, "custom-model");
    assert!(changed.voice_labels.is_empty());
    Ok(())
}

#[tokio::test]
async fn changing_a_compatible_endpoint_cannot_reuse_its_vault_credential() -> TestResult {
    let mut snapshot = ExtensionConfigSnapshot::default();
    snapshot
        .secrets
        .insert("api_key".into(), "dashscope-canary".into());
    snapshot
        .values
        .insert("recognition_provider".into(), json!("openai-compatible"));
    snapshot
        .values
        .insert("recognition_model".into(), json!("example"));
    snapshot.secrets.insert(
        "recognition_credential".into(),
        "https://example.org:8443/team/v1/ private-canary".into(),
    );
    for base in [
        "https://example.org:8443/team/v1",
        "https://example.org:8443/team/v1/",
    ] {
        snapshot
            .values
            .insert("recognition_base_url".into(), json!(base));
        let status = inspect(&snapshot).await?;
        assert!(status.configured);
        assert_eq!(status.recognition_provider, "OpenAI-compatible");
        assert_eq!(status.synthesis_provider, "DashScope");
        assert_eq!(status.recognition_model, "example");
    }
    for base in [
        "https://other.org:8443/team/v1",
        "https://example.org/team/v1",
        "https://example.org:8443/elsewhere",
        "http://127.0.0.1:8080/v1",
    ] {
        snapshot
            .values
            .insert("recognition_base_url".into(), json!(base));
        let status = inspect(&snapshot).await?;
        assert_eq!(status.recognition_state, SpeechState::InvalidConfiguration);
        assert_eq!(status.synthesis_state, SpeechState::Configured);
    }
    snapshot.secrets.remove("recognition_credential");
    assert!(inspect(&snapshot).await?.configured);
    Ok(())
}

#[tokio::test]
async fn invalid_destinations_and_choices_only_disable_the_affected_direction() -> TestResult {
    let mut snapshot = ExtensionConfigSnapshot::default();
    snapshot.secrets.insert("api_key".into(), "canary".into());
    snapshot
        .values
        .insert("synthesis_provider".into(), json!("openai-compatible"));
    snapshot
        .values
        .insert("synthesis_model".into(), json!("model-name"));
    snapshot.values.insert("voice".into(), json!("A"));
    for url in [
        "http://example.org",
        "https:example.org",
        "https:///example.org",
        "https://example.org/v1\u{0000}",
        "http://localhost:9000",
        "https://a:b@host.example/v1",
        "https://example.org/v1?key=canary",
        "https://example.org/#key",
        "file:///tmp/x",
        "ws://127.0.0.1/",
        "http://192.0.2.1/",
        "http://127.0.0.1:0/v1",
    ] {
        snapshot
            .values
            .insert("synthesis_base_url".into(), json!(url));
        let status = inspect(&snapshot).await?;
        assert_eq!(status.recognition_state, SpeechState::Configured);
        assert_eq!(status.synthesis_state, SpeechState::InvalidConfiguration);
    }
    snapshot
        .values
        .insert("synthesis_base_url".into(), json!("http://[::1]:9000/v1"));
    let ready = inspect(&snapshot).await?;
    assert!(ready.configured);
    assert_eq!(ready.synthesis_speed, Some(1.0));
    for (key, value) in [
        ("voice", json!("a".repeat(129))),
        ("voice", json!("  ")),
        ("voice", json!("https://host.example")),
        ("voices", json!(vec!["A"; 65])),
        ("voices", json!(["id", "\t"])),
        ("voices", json!(["A", 4])),
        ("synthesis_speed", json!(0.24)),
        ("synthesis_speed", json!(4.1)),
        ("synthesis_model", json!("")),
    ] {
        let prior = snapshot.values.insert(key.into(), value);
        assert_eq!(
            inspect(&snapshot).await?.synthesis_state,
            SpeechState::InvalidConfiguration
        );
        snapshot.values.remove(key);
        if let Some(value) = prior {
            snapshot.values.insert(key.into(), value);
        }
    }
    Ok(())
}
