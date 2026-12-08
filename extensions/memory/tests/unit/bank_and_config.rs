// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::{BTreeMap, BTreeSet};

use om_ext_memory::env::{
    ENV_SPECS, OMACHINE_MEMORY_EMBEDDER, OMACHINE_MEMORY_HF_ENDPOINT,
    OMACHINE_MEMORY_MAX_INJECT_BYTES, OMACHINE_MEMORY_MODE, OMACHINE_MEMORY_RECENCY_ALPHA,
    OMACHINE_MEMORY_RERANKER, load_fallback_config_from,
};
use om_ext_memory::{
    Embedder as _, EmbedderMode, FallbackEmbedder, FallbackReranker, MemoryMode,
    MemoryRuntimeConfig, ProviderStatus, Reranker as _, RerankerMode, bank_pattern_matches,
    bot_private_bank, decode_f32_le, dot_product, encode_f32_le, is_bot_bank, is_self_bank,
    is_shared_bank, l2_normalize, validate_bank_path, validate_bank_pattern,
};
use proto::{BotId, ExtensionConfigSnapshot, ExtensionManifest};
use serde_json::json;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn extension_manifest_parses_validates_and_starts_without_needs_config() -> TestResult {
    let raw = include_str!("../../extension.toml");
    let manifest: ExtensionManifest = toml::from_str(raw)?;
    manifest.validate()?;

    assert_eq!(manifest.extension.id.as_str(), "memory");
    assert_eq!(
        manifest.config.test_action.as_deref(),
        Some("memory.test_config")
    );

    // Default evaluation must have zero missing required fields so install starts immediately.
    let default_eval = manifest.config.evaluate(&BTreeMap::new(), &BTreeSet::new());
    assert_eq!(default_eval.missing_required, Vec::<String>::new());
    assert!(default_eval.visible_fields.contains("reranker"));
    assert!(default_eval.visible_fields.contains("hf_endpoint"));
    assert!(default_eval.visible_fields.contains("warm_debounce_secs"));

    // Conditional visibility hides reranker/hf_endpoint when embedder = disabled,
    // and hides warm_debounce_secs when mode = explicit_only.
    let mut stored = BTreeMap::new();
    stored.insert("embedder".to_owned(), json!("disabled"));
    stored.insert("mode".to_owned(), json!("explicit_only"));
    let conditional_eval = manifest.config.evaluate(&stored, &BTreeSet::new());
    assert_eq!(conditional_eval.missing_required, Vec::<String>::new());
    assert!(!conditional_eval.visible_fields.contains("reranker"));
    assert!(!conditional_eval.visible_fields.contains("hf_endpoint"));
    assert!(
        !conditional_eval
            .visible_fields
            .contains("warm_debounce_secs")
    );

    Ok(())
}

#[test]
fn bank_path_and_pattern_validation_enforces_safe_hierarchy() -> TestResult {
    for valid in [
        "self/private",
        "self/prefs",
        "work/o-machine",
        "work/o-machine/sub_1.0",
        "bot/b_01",
        "share/family",
        "peer/m_alice",
    ] {
        validate_bank_path(valid)?;
        validate_bank_pattern(valid)?;
    }

    for invalid in [
        "",
        "/self/private",
        "self/private/",
        "self//private",
        "self/../private",
        "self/./private",
        "Self/Private",
        "work/*",
        "work/*/sub",
        "*",
        "self/private space",
    ] {
        assert!(
            validate_bank_path(invalid).is_err(),
            "expected bank path '{invalid}' to be rejected"
        );
    }

    for valid_pat in ["*", "self/*", "work/*", "work/o-machine/*", "share/family"] {
        validate_bank_pattern(valid_pat)?;
    }
    for invalid_pat in ["", "/*", "work/**", "work/*/sub", "Self/*"] {
        assert!(
            validate_bank_pattern(invalid_pat).is_err(),
            "expected bank pattern '{invalid_pat}' to be rejected"
        );
    }

    assert!(bank_pattern_matches("*", "self/private"));
    assert!(bank_pattern_matches("work/*", "work/o-machine"));
    assert!(bank_pattern_matches("work/*", "work/o-machine/phase1"));
    assert!(!bank_pattern_matches("work/*", "work"));
    assert!(!bank_pattern_matches("work/*", "worker/a"));
    assert!(bank_pattern_matches("self/prefs", "self/prefs"));
    assert!(!bank_pattern_matches("self/prefs", "self/private"));

    assert!(is_self_bank("self/private"));
    assert!(is_bot_bank(&bot_private_bank(&BotId::new("b_01")?)));
    assert!(is_shared_bank("work/o-machine"));
    assert!(is_shared_bank("share/family"));
    assert!(is_shared_bank("peer/m_alice"));
    assert!(!is_shared_bank("self/private"));
    assert!(!is_shared_bank("bot/b_01"));
    Ok(())
}

#[test]
fn single_track_config_prefers_host_snapshot_over_env_fallback() -> TestResult {
    let env_map = BTreeMap::from([
        (OMACHINE_MEMORY_MODE, "sleep_only"),
        (OMACHINE_MEMORY_EMBEDDER, "disabled"),
        (OMACHINE_MEMORY_RERANKER, "local_onnx"),
        (OMACHINE_MEMORY_HF_ENDPOINT, "https://hf-mirror.com"),
        (OMACHINE_MEMORY_MAX_INJECT_BYTES, "2048"),
        (OMACHINE_MEMORY_RECENCY_ALPHA, "0.25"),
    ]);
    let fallback = load_fallback_config_from(|k| env_map.get(k).map(|v| (*v).to_owned()))?;
    assert_eq!(fallback.mode, MemoryMode::SleepOnly);
    assert_eq!(fallback.embedder, EmbedderMode::Disabled);
    // Disabled embedder coerces reranker/hf_endpoint off cleanly.
    assert_eq!(fallback.reranker, RerankerMode::Disabled);
    assert_eq!(fallback.hf_endpoint, None);
    assert_eq!(fallback.max_inject_bytes, 2048);

    // Unmanaged snapshot (empty extension_id) uses fallback.
    let empty_snap = ExtensionConfigSnapshot::default();
    assert_eq!(
        MemoryRuntimeConfig::resolve(&empty_snap, &fallback),
        fallback
    );

    // Host-managed snapshot is authoritative and does not blend fallback env values.
    let managed_snap = ExtensionConfigSnapshot {
        extension_id: "memory".to_owned(),
        schema_version: 1,
        revision: 3,
        values: BTreeMap::from([
            ("mode".to_owned(), json!("auto")),
            ("embedder".to_owned(), json!("local_onnx")),
            ("reranker".to_owned(), json!("disabled")),
            ("max_inject_bytes".to_owned(), json!(6144)),
            ("recency_alpha".to_owned(), json!(0.15)),
        ]),
        secrets: BTreeMap::new(),
    };
    let resolved = MemoryRuntimeConfig::resolve(&managed_snap, &fallback);
    assert_eq!(resolved.mode, MemoryMode::Auto);
    assert_eq!(resolved.embedder, EmbedderMode::LocalOnnx);
    assert_eq!(resolved.reranker, RerankerMode::Disabled);
    assert_eq!(resolved.max_inject_bytes, 6144);
    assert!((resolved.recency_alpha - 0.15).abs() < 1e-9);
    Ok(())
}

#[test]
fn env_specs_follow_omachine_prefix_convention() {
    assert_ne!(ENV_SPECS, []);
    for spec in ENV_SPECS {
        assert!(
            !spec.name.starts_with("OM_"),
            "forbidden OM_* prefix in ENV_SPECS: {}",
            spec.name
        );
    }
}

#[tokio::test]
async fn fallback_providers_and_vector_codec_behave_cleanly() -> TestResult {
    let embedder = FallbackEmbedder::new(EmbedderMode::LocalOnnx);
    assert!(matches!(
        embedder.status(),
        ProviderStatus::Unavailable { .. }
    ));
    assert!(embedder.embed_query("hello").await?.is_none());
    embedder.apply_config(&MemoryRuntimeConfig {
        embedder: EmbedderMode::Disabled,
        ..MemoryRuntimeConfig::default()
    });
    assert_eq!(embedder.status(), ProviderStatus::Disabled);

    let reranker = FallbackReranker::new(RerankerMode::LocalOnnx);
    assert!(matches!(
        reranker.status(),
        ProviderStatus::Unavailable { .. }
    ));
    assert!(reranker.score_pairs("q", &["p1"]).await?.is_none());
    reranker.apply_config(&MemoryRuntimeConfig {
        reranker: RerankerMode::Disabled,
        ..MemoryRuntimeConfig::default()
    });
    assert_eq!(reranker.status(), ProviderStatus::Disabled);

    let mut v = vec![3.0_f32, 4.0_f32];
    assert!(l2_normalize(&mut v));
    assert!((dot_product(&v, &v) - 1.0).abs() < 1e-6);

    let bytes = encode_f32_le(&v);
    let decoded = decode_f32_le(&bytes).ok_or("decode_f32_le failed")?;
    assert_eq!(decoded, v);
    assert!(decode_f32_le(&[1, 2, 3]).is_none());
    Ok(())
}
