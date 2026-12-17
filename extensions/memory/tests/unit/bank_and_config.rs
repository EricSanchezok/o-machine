// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::{BTreeMap, BTreeSet};

use om_ext_memory::env::{
    OMACHINE_MEMORY_EMBEDDER, OMACHINE_MEMORY_HF_ENDPOINT, OMACHINE_MEMORY_MAX_INJECT_BYTES,
    OMACHINE_MEMORY_MODE, OMACHINE_MEMORY_MODEL, OMACHINE_MEMORY_MODEL_SLOT,
    OMACHINE_MEMORY_REASONING_EFFORT, OMACHINE_MEMORY_RECENCY_ALPHA, OMACHINE_MEMORY_RERANKER,
    load_fallback_config_from,
};
use om_ext_memory::{
    EmbedderMode, MemoryMode, MemoryRuntimeConfig, RerankerMode, bank_pattern_matches,
    bot_private_bank, decode_f32_le, dot_product, encode_f32_le, is_bot_bank, is_self_bank,
    is_shared_bank, l2_normalize, validate_bank_path, validate_bank_pattern,
};
use proto::{
    BotId, ExtensionConfigSnapshot, ExtensionManifest, InferenceTarget, ModelSlot, ReasoningEffort,
};
use serde_json::json;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn extension_manifest_parses_validates_and_starts_without_needs_config() -> TestResult {
    let raw = include_str!("../../extension.toml");
    let manifest: ExtensionManifest = toml::from_str(raw)?;
    manifest.validate()?;

    let ext_id = manifest.default_extension_id()?;
    assert_eq!(manifest.extension.package.as_str(), "omachine/memory");
    assert_eq!(ext_id.as_str(), "memory");
    assert_eq!(
        manifest.config.test_action.as_deref(),
        Some("$self.test_config")
    );
    assert_eq!(
        manifest.config.resolve_test_action(&ext_id)?.as_deref(),
        Some("memory.test_config")
    );

    // Default evaluation must have zero missing required fields so install starts immediately,
    // hiding custom-only `model` / `reasoning_effort` while `model_slot = "utility"`.
    let default_eval = manifest.config.evaluate(&BTreeMap::new(), &BTreeSet::new());
    assert_eq!(default_eval.missing_required, Vec::<String>::new());
    assert!(default_eval.visible_fields.contains("model_slot"));
    assert!(!default_eval.visible_fields.contains("model"));
    assert!(!default_eval.visible_fields.contains("reasoning_effort"));
    assert!(default_eval.visible_fields.contains("reranker"));
    let reranker_field = manifest
        .config
        .fields
        .iter()
        .find(|f| f.key == "reranker")
        .ok_or("missing reranker field in extension.toml")?;
    assert_eq!(reranker_field.default.as_ref(), Some(&json!("disabled")));
    assert!(default_eval.visible_fields.contains("hf_endpoint"));
    assert!(default_eval.visible_fields.contains("warm_debounce_secs"));

    // Selecting `model_slot = "custom"` reveals required `model` and optional `reasoning_effort`.
    let custom_missing = manifest.config.evaluate(
        &BTreeMap::from([("model_slot".to_owned(), json!("custom"))]),
        &BTreeSet::new(),
    );
    assert!(custom_missing.visible_fields.contains("model"));
    assert!(custom_missing.visible_fields.contains("reasoning_effort"));
    assert_eq!(custom_missing.missing_required, vec!["model".to_owned()]);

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
    assert_eq!(
        resolved.inference_target,
        InferenceTarget::Slot(ModelSlot::Utility)
    );
    assert_eq!(resolved.embedder, EmbedderMode::LocalOnnx);
    assert_eq!(resolved.reranker, RerankerMode::Disabled);
    assert_eq!(resolved.max_inject_bytes, 6144);
    assert!((resolved.recency_alpha - 0.15).abs() < 1e-9);

    // Host-managed snapshot with `model_slot = "custom"` resolves explicit model + effort.
    let custom_snap = ExtensionConfigSnapshot {
        extension_id: "memory".to_owned(),
        schema_version: 1,
        revision: 4,
        values: BTreeMap::from([
            ("model_slot".to_owned(), json!("custom")),
            ("model".to_owned(), json!("deepseek/deepseek-flash")),
            ("reasoning_effort".to_owned(), json!("low")),
        ]),
        secrets: BTreeMap::new(),
    };
    let resolved_custom = MemoryRuntimeConfig::resolve(&custom_snap, &fallback);
    assert_eq!(
        resolved_custom.inference_target,
        InferenceTarget::model("deepseek/deepseek-flash", Some(ReasoningEffort::Low))
    );

    // Standalone env vars enforce strict slot XOR model and forbid reasoning_effort with slot.
    let slot_env = load_fallback_config_from(|k| {
        (k == OMACHINE_MEMORY_MODEL_SLOT).then(|| "default".to_owned())
    })?;
    assert_eq!(
        slot_env.inference_target,
        InferenceTarget::Slot(ModelSlot::Default)
    );
    let custom_env = load_fallback_config_from(|k| match k {
        OMACHINE_MEMORY_MODEL_SLOT => Some("custom".to_owned()),
        OMACHINE_MEMORY_MODEL => Some("deepseek/deepseek-flash".to_owned()),
        OMACHINE_MEMORY_REASONING_EFFORT => Some("off".to_owned()),
        _ => None,
    })?;
    assert_eq!(
        custom_env.inference_target,
        InferenceTarget::model("deepseek/deepseek-flash", Some(ReasoningEffort::Off))
    );
    assert!(
        load_fallback_config_from(|k| match k {
            OMACHINE_MEMORY_MODEL_SLOT => Some("utility".to_owned()),
            OMACHINE_MEMORY_REASONING_EFFORT => Some("low".to_owned()),
            _ => None,
        })
        .is_err()
    );
    assert!(
        load_fallback_config_from(|k| match k {
            OMACHINE_MEMORY_MODEL_SLOT => Some("custom".to_owned()),
            _ => None,
        })
        .is_err()
    );
    Ok(())
}

#[test]
fn reranker_defaults_to_disabled_and_allows_explicit_opt_in() -> TestResult {
    assert_eq!(RerankerMode::default(), RerankerMode::Disabled);
    let defaults = MemoryRuntimeConfig::default();
    assert_eq!(defaults.embedder, EmbedderMode::LocalOnnx);
    assert_eq!(defaults.reranker, RerankerMode::Disabled);

    let env_defaults = load_fallback_config_from(|_| None)?;
    assert_eq!(env_defaults.reranker, RerankerMode::Disabled);

    let env_opt_in = load_fallback_config_from(|k| {
        (k == OMACHINE_MEMORY_RERANKER).then(|| "local_onnx".to_owned())
    })?;
    assert_eq!(env_opt_in.reranker, RerankerMode::LocalOnnx);

    // Managed host snapshot omitting `reranker` inherits `disabled` default even when embedder is active.
    let snap_default = ExtensionConfigSnapshot {
        extension_id: "memory".to_owned(),
        schema_version: 1,
        revision: 1,
        values: BTreeMap::from([("embedder".to_owned(), json!("local_onnx"))]),
        secrets: BTreeMap::new(),
    };
    assert_eq!(
        MemoryRuntimeConfig::resolve(&snap_default, &env_opt_in).reranker,
        RerankerMode::Disabled
    );

    let snap_opt_in = ExtensionConfigSnapshot {
        extension_id: "memory".to_owned(),
        schema_version: 1,
        revision: 2,
        values: BTreeMap::from([
            ("embedder".to_owned(), json!("local_onnx")),
            ("reranker".to_owned(), json!("local_onnx")),
        ]),
        secrets: BTreeMap::new(),
    };
    assert_eq!(
        MemoryRuntimeConfig::resolve(&snap_opt_in, &defaults).reranker,
        RerankerMode::LocalOnnx
    );
    Ok(())
}

#[test]
fn vector_codec_normalizes_and_round_trips_f32_le() -> TestResult {
    let mut v = vec![3.0_f32, 4.0_f32];
    assert!(l2_normalize(&mut v));
    assert!((dot_product(&v, &v) - 1.0).abs() < 1e-6);

    let bytes = encode_f32_le(&v);
    let decoded = decode_f32_le(&bytes).ok_or("decode_f32_le failed")?;
    assert_eq!(decoded, v);
    assert!(decode_f32_le(&[1, 2, 3]).is_none());
    Ok(())
}

#[test]
fn memory_capability_groups_link_cleanly_for_default_and_custom_sources() -> TestResult {
    use om_ext_memory::{
        MEMORY_CAPABILITY_GROUP, MemoryManager, TOOL_DRILL_DOWN, TOOL_FORGET, TOOL_RECALL,
        TOOL_REMEMBER,
    };
    use proto::SourceId;
    use proto::capability::{
        encode_remote_capability_name, link_capability_template, link_schema_descriptions,
        namespace_remote_group,
    };

    for raw_source in ["ext:memory", "ext:memory-prod"] {
        let source_id = SourceId::new(raw_source)?;
        for group in MemoryManager::capability_groups() {
            let namespaced = namespace_remote_group(&source_id, &group.name);
            let raw_names: Vec<&str> = group.entries.iter().map(|e| e.name.as_str()).collect();

            if let Some(claim) = &group.claim {
                let linked = link_capability_template(claim, &namespaced, &raw_names);
                assert!(
                    linked.unresolved.is_empty(),
                    "claim unresolved: {:?}",
                    linked.unresolved
                );
            }
            let inst = group
                .instructions
                .as_deref()
                .ok_or("missing memory instructions")?;
            let linked_inst = link_capability_template(inst, &namespaced, &raw_names);
            assert!(
                linked_inst.unresolved.is_empty(),
                "instructions unresolved: {:?}",
                linked_inst.unresolved
            );
            for tool in [TOOL_RECALL, TOOL_DRILL_DOWN, TOOL_REMEMBER] {
                let expected =
                    encode_remote_capability_name(&source_id, MEMORY_CAPABILITY_GROUP, tool);
                assert!(
                    linked_inst.text.contains(&expected),
                    "expected '{expected}' in linked instructions: {}",
                    linked_inst.text
                );
            }
            let forget_entry = group
                .entries
                .iter()
                .find(|e| e.name == TOOL_FORGET)
                .ok_or("missing forget entry")?;
            assert_eq!(
                forget_entry.exposure,
                Some(proto::capability::AgentExposure::Foreground),
                "memory__forget must be narrowed to Foreground at Stage-1"
            );
            for entry in &group.entries {
                let desc = link_capability_template(&entry.description, &namespaced, &raw_names);
                assert_eq!(desc.unresolved, Vec::<String>::new());
                if entry.name == TOOL_FORGET {
                    let expected_recall = encode_remote_capability_name(
                        &source_id,
                        MEMORY_CAPABILITY_GROUP,
                        TOOL_RECALL,
                    );
                    assert!(desc.text.contains(&expected_recall));
                }
                let mut schema = entry.params_schema.clone();
                let schema_unresolved =
                    link_schema_descriptions(&mut schema, &namespaced, &raw_names);
                assert_eq!(schema_unresolved, Vec::<String>::new());
            }
        }
    }
    Ok(())
}

#[test]
fn memory_capability_effects_are_valid_and_fail_closed() -> TestResult {
    use om_ext_memory::{MemoryManager, TOOL_DRILL_DOWN, TOOL_FORGET, TOOL_RECALL, TOOL_REMEMBER};
    use proto::capability::{CapabilityEffect, resolve_effect_resources, resource_sets_overlap};
    use serde_json::json;

    let groups = MemoryManager::capability_groups();
    assert_eq!(groups.len(), 1);
    let entries = &groups[0].entries;
    for entry in entries {
        assert_eq!(
            entry.effect.validate_patterns(),
            Ok(()),
            "invalid effect pattern on memory tool '{}'",
            entry.name
        );
    }

    let find = |name: &str| {
        entries
            .iter()
            .find(|e| e.name == name)
            .map(|e| &e.effect)
            .ok_or_else(|| format!("missing tool {name}"))
    };

    assert_eq!(
        find(TOOL_RECALL)?,
        &CapabilityEffect::read_only(vec!["bank:{bank}".to_owned()])
    );
    assert_eq!(
        find(TOOL_DRILL_DOWN)?,
        &CapabilityEffect::read_only(vec![
            "memory:{memory_id}".to_owned(),
            "episode:{episode_id}".to_owned(),
        ])
    );
    assert_eq!(
        find(TOOL_REMEMBER)?,
        &CapabilityEffect::deferrable(Vec::new(), vec!["bank:{bank}".to_owned()])
    );
    assert_eq!(
        find(TOOL_FORGET)?,
        &CapabilityEffect::deferrable(
            vec!["bank:{bank}".to_owned(), "memory:{memory_id}".to_owned()],
            vec!["bank:{bank}".to_owned(), "memory:{memory_id}".to_owned()],
        )
    );

    // Disjoint explicit banks commute; omitted bank widens fail-closed to `bank:*`.
    let w_prefs = resolve_effect_resources(
        find(TOOL_REMEMBER)?.writes(),
        &json!({ "bank": "self/prefs" }),
    );
    let r_work =
        resolve_effect_resources(find(TOOL_RECALL)?.reads(), &json!({ "bank": "work/api" }));
    let r_any = resolve_effect_resources(find(TOOL_RECALL)?.reads(), &json!({ "query": "pref" }));
    assert!(!resource_sets_overlap(&w_prefs, &r_work));
    assert!(resource_sets_overlap(&w_prefs, &r_any));
    Ok(())
}
