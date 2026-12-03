// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for `ModelCatalog`, `models.dev` v2 parsing, `discover_providers_from_env`, and 5-bucket pricing.

use std::collections::HashMap;

use kernel::telemetry::Usage;
use oracle::{
    ModelCatalog, ModelPricing, ProviderConfig, WireProtocol, discover_providers_from_env,
};

use crate::TestResult;

#[test]
fn builtin_catalog_loads_full_models_dev_checkpoint_without_deprecated_models() -> TestResult {
    let catalog = ModelCatalog::builtin();
    assert!(catalog.provider_count() >= 250);
    for provider in catalog.providers() {
        for model in provider.models.values() {
            assert!(
                !model.deprecated,
                "builtin checkpoint must exclude deprecated {}",
                model.spec.id
            );
        }
    }

    let openai = catalog.provider("openai").ok_or("missing openai")?;
    assert_eq!(openai.protocol, WireProtocol::OpenAiResponses);
    assert_eq!(openai.base_url, "https://api.openai.com/v1");
    assert!(catalog.model("openai", "gpt-5.6").is_some());

    let anthropic = catalog.provider("anthropic").ok_or("missing anthropic")?;
    assert_eq!(anthropic.protocol, WireProtocol::Anthropic);
    let sonnet = catalog
        .model("anthropic", "claude-sonnet-4-6")
        .ok_or("missing sonnet")?;
    assert!(sonnet.spec.supports_mime("image/png"));
    assert!(sonnet.spec.supports_mime("application/pdf"));
    assert_eq!(sonnet.spec.max_context_tokens, 1_000_000);

    let google = catalog.provider("google").ok_or("missing google")?;
    assert_eq!(google.protocol, WireProtocol::Gemini);
    assert!(google.env.iter().any(|k| k == "GEMINI_API_KEY"));
    assert!(catalog.model("google", "gemini-4-argon").is_some());

    let deepseek = catalog
        .model("deepseek", "deepseek-v4-pro")
        .ok_or("missing deepseek-v4-pro")?;
    assert_eq!(
        deepseek.interleaved_reasoning_field.as_deref(),
        Some("reasoning_content")
    );
    Ok(())
}

#[test]
fn models_dev_v2_parser_handles_openrouter_slashes_interleaved_and_unsupported_sdks() -> TestResult
{
    let raw = r#"{
      "openrouter": {
        "id": "openrouter",
        "name": "OpenRouter",
        "npm": "@openrouter/ai-sdk-provider",
        "api": "https://openrouter.ai/api/v1/",
        "env": ["OPENROUTER_API_KEY"],
        "models": {
          "anthropic/claude-sonnet-4-6": {
            "id": "anthropic/claude-sonnet-4-6",
            "reasoning": true,
            "tool_call": true,
            "interleaved": true,
            "modalities": { "input": ["text", "image", "pdf"], "output": ["text"] },
            "limit": { "context": 200000, "output": 64000 },
            "cost": { "input": 3.0, "output": 15.0, "cache_read": 0.3 }
          }
        }
      },
      "custom_kimi": {
        "npm": "@ai-sdk/openai-compatible",
        "api": "https://api.moonshot.ai/v1",
        "env": ["MOONSHOT_API_KEY"],
        "models": {
          "kimi-k2": {
            "reasoning": true,
            "interleaved": { "field": "reasoning_content" },
            "modalities": { "input": ["text", "image/webp"] },
            "limit": { "context": 262144, "output": 32768 }
          }
        }
      },
      "amazon-bedrock": {
        "npm": "@ai-sdk/amazon-bedrock",
        "env": ["AWS_ACCESS_KEY_ID"],
        "models": {}
      }
    }"#;

    let catalog = ModelCatalog::from_models_dev_json(raw)?;
    assert_eq!(catalog.provider_count(), 2);
    assert!(catalog.provider("amazon-bedrock").is_none());

    let or_model = catalog
        .model("openrouter", "anthropic/claude-sonnet-4-6")
        .ok_or("missing openrouter model")?;
    assert_eq!(or_model.spec.max_context_tokens, 200_000);
    assert!(or_model.interleaved_reasoning_field.is_none());

    let kimi = catalog
        .model("custom_kimi", "kimi-k2")
        .ok_or("missing kimi")?;
    assert_eq!(
        kimi.interleaved_reasoning_field.as_deref(),
        Some("reasoning_content")
    );
    assert!(kimi.spec.supports_mime("image/webp"));
    assert!(!kimi.spec.supports_mime("application/pdf"));
    Ok(())
}

#[test]
fn env_discovery_respects_ordered_fallbacks_and_debug_redacts_api_keys() -> TestResult {
    let catalog = ModelCatalog::builtin();
    let env_map = HashMap::from([
        ("DEEPSEEK_API_KEY", "sk-ds-secret-123"),
        ("GOOGLE_API_KEY", "   "),
        ("GEMINI_API_KEY", "gm-secret-456"),
    ]);

    let discovered =
        discover_providers_from_env(&catalog, |key| env_map.get(key).map(|v| (*v).to_owned()));

    let ds = discovered.get("deepseek").ok_or("missing deepseek")?;
    assert_eq!(ds.protocol, WireProtocol::OpenAiChat);
    assert_eq!(ds.api_key.as_deref(), Some("sk-ds-secret-123"));

    let gg = discovered.get("google").ok_or("missing google")?;
    assert_eq!(gg.protocol, WireProtocol::Gemini);
    assert_eq!(gg.api_key.as_deref(), Some("gm-secret-456"));

    // Verify Debug output redacts API keys cleanly.
    let dbg_str = format!("{ds:?}");
    assert!(!dbg_str.contains("sk-ds-secret-123"));
    assert!(dbg_str.contains("[REDACTED]"));
    let cfg = ProviderConfig::new(
        WireProtocol::Anthropic,
        "https://api.anthropic.com/v1",
        Some("sk-ant-999".to_owned()),
    );
    assert!(!format!("{cfg:?}").contains("sk-ant-999"));
    Ok(())
}

#[test]
fn five_bucket_pricing_estimates_exact_disjoint_cost() -> TestResult {
    let pricing = ModelPricing {
        input: 3.0,
        output: 15.0,
        reasoning: Some(20.0),
        cache_read: Some(0.3),
        cache_write: Some(3.75),
    };
    let usage = Usage {
        model: "claude-sonnet-4-6".to_owned(),
        vendor: "anthropic".to_owned(),
        input_tokens: 1_000_000,
        cached_read_tokens: 1_000_000,
        cached_write_tokens: 1_000_000,
        output_tokens: 1_000_000,
        reasoning_tokens: 500_000,
        cost_usd: None,
        ttft_ms: Some(10),
        latency_ms: 50,
    };
    let cost = pricing.estimate_cost_usd(&usage).ok_or("missing cost")?;
    // 3.0 + 0.3 + 3.75 + 15.0 + 10.0 = 32.05
    assert!((cost - 32.05).abs() < 1e-9);
    Ok(())
}
