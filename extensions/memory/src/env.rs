// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single authoritative process environment registry for `om-ext-memory` (`oms-ext-memory` and
//! `om-memory`).
//!
//! Architectural invariant:
//! - This module is the **only** file in `extensions/memory/src/` permitted to access `std::env`
//!   (enforced by `scripts/verify-rust-hygiene.mjs`).
//! - In `oms`-supervised mode, runtime knobs come from host-managed declarative `[config]`
//!   (`LiveExtensionConfig`). `OMACHINE_MEMORY_*` env vars apply strictly as standalone/sidecar
//!   fallbacks when no host config snapshot is present (`revision == 0`).

#[cfg(feature = "host")]
use std::path::PathBuf;

pub use host::env::EnvVarSpec;
#[cfg(feature = "client")]
pub use host::extension::{
    OMACHINE_CLI_ENV_ENDPOINT, OMACHINE_CLI_ENV_JSON, OMACHINE_CLI_ENV_MACHINE,
    OMACHINE_CLI_ENV_MACHINE_ID, OMACHINE_CLI_ENV_TOKEN,
};
#[cfg(feature = "client")]
use host::theme::{ColorMode, detect_color_mode_from};
#[cfg(feature = "client")]
pub use sdk::cli::CLI_ENV_SPECS;
#[cfg(feature = "host")]
pub use sdk::daemon::{DAEMON_ENV_SPECS, ExtensionRuntimeEnv};

use proto::{InferenceTarget, ModelSlot, ReasoningEffort};

use crate::config::MemoryRuntimeConfig;
use crate::contract::{EmbedderMode, MemoryError, MemoryMode, RerankerMode, Result};

/// Standalone / sidecar O-Machine server endpoint URL(s) (comma-separated for failover).
pub const OMACHINE_MEMORY_ENDPOINT: &str = "OMACHINE_MEMORY_ENDPOINT";
/// Standalone / sidecar bearer token with `planes.extension = true`.
pub const OMACHINE_MEMORY_TOKEN: &str = "OMACHINE_MEMORY_TOKEN";
/// Standalone / sidecar path to a non-world-readable bearer token file.
pub const OMACHINE_MEMORY_TOKEN_FILE: &str = "OMACHINE_MEMORY_TOKEN_FILE";
/// Explicitly permit connecting to non-loopback plaintext `http://`/`ws://` (e.g. private Docker bridge).
pub const OMACHINE_ALLOW_INSECURE_HTTP: &str =
    host::extension::OMACHINE_CLI_ENV_ALLOW_INSECURE_HTTP;
/// Standalone / sidecar authoritative `SourceId` bound to the bearer token (default `"ext:memory"`).
pub const OMACHINE_MEMORY_SOURCE_ID: &str = "OMACHINE_MEMORY_SOURCE_ID";
/// Standalone / sidecar private data directory holding `memory.db` and cached model weights.
pub const OMACHINE_MEMORY_DATA_DIR: &str = "OMACHINE_MEMORY_DATA_DIR";
/// Fallback ingestion mode (`auto`, `sleep_only`, `explicit_only`).
pub const OMACHINE_MEMORY_MODE: &str = "OMACHINE_MEMORY_MODE";
/// Fallback kernel model slot (`utility|default|bot|arbiter|custom`; default `utility`).
pub const OMACHINE_MEMORY_MODEL_SLOT: &str = "OMACHINE_MEMORY_MODEL_SLOT";
/// Fallback explicit Oracle model override for background extraction/consolidation (`custom` mode).
pub const OMACHINE_MEMORY_MODEL: &str = "OMACHINE_MEMORY_MODEL";
/// Fallback optional reasoning effort for explicit `OMACHINE_MEMORY_MODEL` (`off|low|medium|high|max`).
pub const OMACHINE_MEMORY_REASONING_EFFORT: &str = "OMACHINE_MEMORY_REASONING_EFFORT";
/// Fallback embedding provider mode (`local_onnx`, `disabled`).
pub const OMACHINE_MEMORY_EMBEDDER: &str = "OMACHINE_MEMORY_EMBEDDER";
/// Fallback cross-encoder reranker mode (`local_onnx`, `disabled`).
pub const OMACHINE_MEMORY_RERANKER: &str = "OMACHINE_MEMORY_RERANKER";
/// Fallback Hugging Face endpoint override for model downloads.
pub const OMACHINE_MEMORY_HF_ENDPOINT: &str = "OMACHINE_MEMORY_HF_ENDPOINT";
/// Standard upstream Hugging Face mirror env var honored when `OMACHINE_MEMORY_HF_ENDPOINT` is unset.
pub const HF_ENDPOINT: &str = "HF_ENDPOINT";
/// Fallback `Zone 3A` maximum UTF-8 injection bytes (`512..=16_384`).
pub const OMACHINE_MEMORY_MAX_INJECT_BYTES: &str = "OMACHINE_MEMORY_MAX_INJECT_BYTES";
/// Fallback gentle recency tie-break modifier (`0.0..=1.0`).
pub const OMACHINE_MEMORY_RECENCY_ALPHA: &str = "OMACHINE_MEMORY_RECENCY_ALPHA";
/// Fallback Warm Observer quiet debounce seconds (`5..=3_600`).
pub const OMACHINE_MEMORY_WARM_DEBOUNCE_SECS: &str = "OMACHINE_MEMORY_WARM_DEBOUNCE_SECS";
/// Fallback Dreamer idle threshold in minutes (`5..=1_440`).
pub const OMACHINE_MEMORY_DREAM_IDLE_MINS: &str = "OMACHINE_MEMORY_DREAM_IDLE_MINS";
/// Fallback observation clustering threshold (`2..=50`).
pub const OMACHINE_MEMORY_CLUSTER_MIN_ITEMS: &str = "OMACHINE_MEMORY_CLUSTER_MIN_ITEMS";

/// Standalone and fallback environment variable descriptors for `om-ext-memory`.
pub const MEMORY_ENV_SPECS: &[EnvVarSpec] = &[
    EnvVarSpec {
        name: OMACHINE_MEMORY_ENDPOINT,
        scope: "memory.sidecar",
        default_hint: "<unset; falls back to OMACHINE_EXT_ENDPOINT>",
        sensitive: false,
        description: "O-Machine HTTP(S) endpoint URL(s) for standalone sidecar mode",
    },
    EnvVarSpec {
        name: OMACHINE_MEMORY_TOKEN,
        scope: "memory.sidecar",
        default_hint: "<unset; falls back to OMACHINE_EXT_TOKEN>",
        sensitive: true,
        description: "Bearer token with Extension Plane permission for standalone sidecar mode",
    },
    EnvVarSpec {
        name: OMACHINE_MEMORY_TOKEN_FILE,
        scope: "memory.sidecar",
        default_hint: "<unset>",
        sensitive: false,
        description: "Path to non-world-readable bearer token file for standalone sidecar mode",
    },
    EnvVarSpec {
        name: OMACHINE_ALLOW_INSECURE_HTTP,
        scope: "memory.sidecar",
        default_hint: "false",
        sensitive: false,
        description: "Permit plaintext http:// or ws:// to non-loopback endpoints",
    },
    EnvVarSpec {
        name: OMACHINE_MEMORY_SOURCE_ID,
        scope: "memory.sidecar",
        default_hint: "ext:memory",
        sensitive: false,
        description: "Authoritative SourceId bound to the bearer token in standalone mode",
    },
    EnvVarSpec {
        name: OMACHINE_MEMORY_DATA_DIR,
        scope: "memory.sidecar",
        default_hint: "<unset; falls back to OMACHINE_EXT_DATA_DIR>",
        sensitive: false,
        description: "Private data directory storing memory.db and cached model weights",
    },
    EnvVarSpec {
        name: OMACHINE_MEMORY_MODE,
        scope: "memory.fallback",
        default_hint: "auto",
        sensitive: false,
        description: "Fallback ingestion mode when host declarative config is unavailable",
    },
    EnvVarSpec {
        name: OMACHINE_MEMORY_MODEL_SLOT,
        scope: "memory.fallback",
        default_hint: "utility",
        sensitive: false,
        description: "Fallback kernel model slot (utility|default|bot|arbiter|custom) when host config is unavailable",
    },
    EnvVarSpec {
        name: OMACHINE_MEMORY_MODEL,
        scope: "memory.fallback",
        default_hint: "<unset; required when model_slot=custom>",
        sensitive: false,
        description: "Fallback explicit Oracle model override when host config is unavailable",
    },
    EnvVarSpec {
        name: OMACHINE_MEMORY_REASONING_EFFORT,
        scope: "memory.fallback",
        default_hint: "<provider default>",
        sensitive: false,
        description: "Fallback reasoning effort for explicit OMACHINE_MEMORY_MODEL (forbidden with slot mode)",
    },
    EnvVarSpec {
        name: OMACHINE_MEMORY_EMBEDDER,
        scope: "memory.fallback",
        default_hint: "local_onnx",
        sensitive: false,
        description: "Fallback embedding provider mode (local_onnx or disabled)",
    },
    EnvVarSpec {
        name: OMACHINE_MEMORY_RERANKER,
        scope: "memory.fallback",
        default_hint: "local_onnx",
        sensitive: false,
        description: "Fallback cross-encoder reranker mode (local_onnx or disabled)",
    },
    EnvVarSpec {
        name: OMACHINE_MEMORY_HF_ENDPOINT,
        scope: "memory.fallback",
        default_hint: "<auto probe>",
        sensitive: false,
        description: "Fallback Hugging Face mirror URL override for local ONNX downloads",
    },
    EnvVarSpec {
        name: HF_ENDPOINT,
        scope: "memory.fallback",
        default_hint: "<auto probe>",
        sensitive: false,
        description: "Standard Hugging Face mirror endpoint honored when OMACHINE_MEMORY_HF_ENDPOINT is unset",
    },
    EnvVarSpec {
        name: OMACHINE_MEMORY_MAX_INJECT_BYTES,
        scope: "memory.fallback",
        default_hint: "4096",
        sensitive: false,
        description: "Fallback Zone 3A UTF-8 injection budget in bytes (512..=32768)",
    },
    EnvVarSpec {
        name: OMACHINE_MEMORY_RECENCY_ALPHA,
        scope: "memory.fallback",
        default_hint: "0.1",
        sensitive: false,
        description: "Fallback gentle recency modifier weight (0.0..=1.0)",
    },
    EnvVarSpec {
        name: OMACHINE_MEMORY_WARM_DEBOUNCE_SECS,
        scope: "memory.fallback",
        default_hint: "20",
        sensitive: false,
        description: "Fallback Warm Observer debounce window in seconds (5..=3600)",
    },
    EnvVarSpec {
        name: OMACHINE_MEMORY_DREAM_IDLE_MINS,
        scope: "memory.fallback",
        default_hint: "20",
        sensitive: false,
        description: "Fallback Dreamer idle interval in minutes (5..=1440)",
    },
    EnvVarSpec {
        name: OMACHINE_MEMORY_CLUSTER_MIN_ITEMS,
        scope: "memory.fallback",
        default_hint: "5",
        sensitive: false,
        description: "Fallback observation clustering minimum item count (2..=50)",
    },
];

#[cfg(all(feature = "host", feature = "client"))]
const COMBINED_ENV_SPECS: [EnvVarSpec;
    DAEMON_ENV_SPECS.len() + MEMORY_ENV_SPECS.len() + CLI_ENV_SPECS.len() - 2] = {
    const fn str_eq(a: &str, b: &str) -> bool {
        let ab = a.as_bytes();
        let bb = b.as_bytes();
        if ab.len() != bb.len() {
            return false;
        }
        let mut i = 0;
        while i < ab.len() {
            if ab[i] != bb[i] {
                return false;
            }
            i += 1;
        }
        true
    }
    let mut out = [EnvVarSpec {
        name: "",
        scope: "",
        default_hint: "",
        sensitive: false,
        description: "",
    }; DAEMON_ENV_SPECS.len() + MEMORY_ENV_SPECS.len() + CLI_ENV_SPECS.len() - 2];
    let mut idx = 0;
    let mut i = 0;
    while i < DAEMON_ENV_SPECS.len() {
        out[idx] = DAEMON_ENV_SPECS[i];
        idx += 1;
        i += 1;
    }
    let mut j = 0;
    while j < MEMORY_ENV_SPECS.len() {
        out[idx] = MEMORY_ENV_SPECS[j];
        idx += 1;
        j += 1;
    }
    let mut k = 0;
    while k < CLI_ENV_SPECS.len() {
        // `OMACHINE_ALLOW_INSECURE_HTTP` is in `MEMORY_ENV_SPECS` and `OMACHINE_EXT_ID` is in `DAEMON_ENV_SPECS`.
        let name = CLI_ENV_SPECS[k].name;
        if !str_eq(name, OMACHINE_ALLOW_INSECURE_HTTP)
            && !str_eq(name, host::extension::OMACHINE_EXT_ID)
        {
            out[idx] = CLI_ENV_SPECS[k];
            idx += 1;
        }
        k += 1;
    }
    out
};

#[cfg(all(feature = "host", not(feature = "client")))]
const HOST_ONLY_ENV_SPECS: [EnvVarSpec; DAEMON_ENV_SPECS.len() + MEMORY_ENV_SPECS.len()] = {
    let mut out = [EnvVarSpec {
        name: "",
        scope: "",
        default_hint: "",
        sensitive: false,
        description: "",
    }; DAEMON_ENV_SPECS.len() + MEMORY_ENV_SPECS.len()];
    let mut idx = 0;
    let mut i = 0;
    while i < DAEMON_ENV_SPECS.len() {
        out[idx] = DAEMON_ENV_SPECS[i];
        idx += 1;
        i += 1;
    }
    let mut j = 0;
    while j < MEMORY_ENV_SPECS.len() {
        out[idx] = MEMORY_ENV_SPECS[j];
        idx += 1;
        j += 1;
    }
    out
};

/// Authoritative registry of every environment variable read by `om-ext-memory`.
#[cfg(all(feature = "host", feature = "client"))]
pub const ENV_SPECS: &[EnvVarSpec] = &COMBINED_ENV_SPECS;
/// Authoritative registry of every environment variable read by `oms-ext-memory`.
#[cfg(all(feature = "host", not(feature = "client")))]
pub const ENV_SPECS: &[EnvVarSpec] = &HOST_ONLY_ENV_SPECS;
/// Authoritative registry of every environment variable read by `om-memory`.
#[cfg(all(feature = "client", not(feature = "host")))]
pub const ENV_SPECS: &[EnvVarSpec] = CLI_ENV_SPECS;
/// Empty fallback registry when compiled without binary features.
#[cfg(not(any(feature = "host", feature = "client")))]
pub const ENV_SPECS: &[EnvVarSpec] = &[];

/// Pure parser building a fallback [`MemoryRuntimeConfig`] from an injectable lookup closure.
pub fn load_fallback_config_from<F>(mut lookup: F) -> Result<MemoryRuntimeConfig>
where
    F: FnMut(&str) -> Option<String>,
{
    let mut cfg = MemoryRuntimeConfig::default();

    if let Some(raw) = non_empty(&mut lookup, OMACHINE_MEMORY_MODE) {
        cfg.mode = MemoryMode::parse(&raw)?;
    }
    let raw_slot = non_empty(&mut lookup, OMACHINE_MEMORY_MODEL_SLOT);
    let raw_model = non_empty(&mut lookup, OMACHINE_MEMORY_MODEL);
    let raw_effort = non_empty(&mut lookup, OMACHINE_MEMORY_REASONING_EFFORT);
    let parsed_effort = match raw_effort {
        Some(ref raw) if !raw.eq_ignore_ascii_case("provider_default") => Some(
            raw.parse::<ReasoningEffort>()
                .map_err(MemoryError::InvalidArgument)?,
        ),
        _ => None,
    };
    cfg.inference_target = match raw_slot.as_deref() {
        None if raw_model.is_none() && parsed_effort.is_none() => {
            InferenceTarget::Slot(ModelSlot::Utility)
        }
        Some(s) if s.eq_ignore_ascii_case("custom") => {
            InferenceTarget::from_wire_fields(None, raw_model, parsed_effort)
                .map_err(MemoryError::InvalidArgument)?
        }
        Some(s) => {
            let slot = s.parse::<ModelSlot>().map_err(|_| {
                MemoryError::InvalidArgument(format!(
                    "invalid {OMACHINE_MEMORY_MODEL_SLOT} '{s}' (expected one of: default, bot, utility, arbiter, custom)"
                ))
            })?;
            InferenceTarget::from_wire_fields(Some(slot), raw_model, parsed_effort)
                .map_err(MemoryError::InvalidArgument)?
        }
        None => InferenceTarget::from_wire_fields(None, raw_model, parsed_effort)
            .map_err(MemoryError::InvalidArgument)?,
    };
    if let Some(raw) = non_empty(&mut lookup, OMACHINE_MEMORY_EMBEDDER) {
        cfg.embedder = EmbedderMode::parse(&raw)?;
    }
    if let Some(raw) = non_empty(&mut lookup, OMACHINE_MEMORY_RERANKER) {
        cfg.reranker = RerankerMode::parse(&raw)?;
    }
    if let Some(raw) = non_empty(&mut lookup, OMACHINE_MEMORY_HF_ENDPOINT)
        .or_else(|| non_empty(&mut lookup, HF_ENDPOINT))
    {
        cfg.hf_endpoint = Some(raw);
    }
    if let Some(raw) = non_empty(&mut lookup, OMACHINE_MEMORY_MAX_INJECT_BYTES) {
        cfg.max_inject_bytes = raw.parse::<usize>().map_err(|_| {
            MemoryError::InvalidArgument(format!(
                "invalid {OMACHINE_MEMORY_MAX_INJECT_BYTES}: '{raw}'"
            ))
        })?;
    }
    if let Some(raw) = non_empty(&mut lookup, OMACHINE_MEMORY_RECENCY_ALPHA) {
        cfg.recency_alpha = raw.parse::<f64>().map_err(|_| {
            MemoryError::InvalidArgument(format!(
                "invalid {OMACHINE_MEMORY_RECENCY_ALPHA}: '{raw}'"
            ))
        })?;
    }
    if let Some(raw) = non_empty(&mut lookup, OMACHINE_MEMORY_WARM_DEBOUNCE_SECS) {
        cfg.warm_debounce_secs = raw.parse::<u64>().map_err(|_| {
            MemoryError::InvalidArgument(format!(
                "invalid {OMACHINE_MEMORY_WARM_DEBOUNCE_SECS}: '{raw}'"
            ))
        })?;
    }
    if let Some(raw) = non_empty(&mut lookup, OMACHINE_MEMORY_DREAM_IDLE_MINS) {
        cfg.dream_idle_mins = raw.parse::<u64>().map_err(|_| {
            MemoryError::InvalidArgument(format!(
                "invalid {OMACHINE_MEMORY_DREAM_IDLE_MINS}: '{raw}'"
            ))
        })?;
    }
    if let Some(raw) = non_empty(&mut lookup, OMACHINE_MEMORY_CLUSTER_MIN_ITEMS) {
        cfg.cluster_min_items = raw.parse::<usize>().map_err(|_| {
            MemoryError::InvalidArgument(format!(
                "invalid {OMACHINE_MEMORY_CLUSTER_MIN_ITEMS}: '{raw}'"
            ))
        })?;
    }

    if cfg.embedder == EmbedderMode::Disabled {
        cfg.reranker = RerankerMode::Disabled;
        cfg.hf_endpoint = None;
    }

    cfg.validate()?;
    Ok(cfg)
}

/// Captures fallback [`MemoryRuntimeConfig`] from the live OS process environment.
#[cfg(feature = "host")]
pub fn load_fallback_config() -> Result<MemoryRuntimeConfig> {
    load_fallback_config_from(|key| std::env::var(key).ok())
}

/// Initializes `RUST_LOG`-aware stderr tracing for `oms-ext-memory` via [`sdk::daemon`].
#[cfg(feature = "host")]
pub fn init_daemon_tracing() {
    sdk::daemon::init_extension_tracing_from(|key| {
        std::env::var(key)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| (key == "RUST_LOG").then(|| "info,ort=warn".to_owned()))
    });
}

/// Loads `oms ExtensionHost`-injected `OMACHINE_EXT_*` variables when running in supervised mode.
#[cfg(feature = "host")]
pub fn try_load_supervised_env() -> std::result::Result<ExtensionRuntimeEnv, String> {
    sdk::daemon::load_daemon_env_from(|key| std::env::var(key).ok())
}

/// Returns `true` when `OMACHINE_EXT_ENDPOINT` is present in the process environment.
#[cfg(feature = "host")]
#[must_use]
pub fn has_supervised_env() -> bool {
    std::env::var(host::extension::OMACHINE_EXT_ENDPOINT).is_ok_and(|v| !v.trim().is_empty())
}

/// Resolves the default standalone data directory when `--data-dir` and `OMACHINE_MEMORY_DATA_DIR`
/// are omitted.
#[cfg(feature = "host")]
#[must_use]
pub fn default_data_dir() -> PathBuf {
    resolve_default_data_dir_from(|key| std::env::var(key).ok(), &std::env::temp_dir())
}

/// Pure resolver for the default standalone data directory outside `/tmp` when XDG/HOME is set.
#[cfg(feature = "host")]
#[must_use]
pub fn resolve_default_data_dir_from<F>(
    mut lookup: F,
    fallback_temp_dir: &std::path::Path,
) -> PathBuf
where
    F: FnMut(&str) -> Option<String>,
{
    for var in ["XDG_DATA_HOME", "XDG_STATE_HOME"] {
        if let Some(dir) = non_empty(&mut lookup, var) {
            return PathBuf::from(dir).join("om-ext-memory");
        }
    }
    if let Some(home) = non_empty(&mut lookup, "HOME") {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("om-ext-memory");
    }
    fallback_temp_dir.join("om-ext-memory")
}

/// Auto-detects [`ColorMode`] for `om-memory` from `stdout` TTY state and `NO_COLOR`.
#[cfg(feature = "client")]
#[must_use]
pub fn detect_color_mode() -> ColorMode {
    detect_color_mode_from(std::env::var_os(host::env::NO_COLOR).is_some())
}

/// Returns `true` when `om` propagated `OMACHINE_JSON=1` (or `"true"` / `"yes"`).
#[cfg(feature = "client")]
#[must_use]
pub fn is_json_env_set() -> bool {
    sdk::cli::ExtensionCliTarget::is_json_env_set_from(|key| std::env::var(key).ok())
}

fn non_empty<F>(lookup: &mut F, key: &str) -> Option<String>
where
    F: FnMut(&str) -> Option<String>,
{
    lookup(key)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}
