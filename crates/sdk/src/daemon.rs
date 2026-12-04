// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared runtime foundation for `oms`-supervised extension daemons (`oms-ext-<id>`):
//! pure injectable `OMACHINE_EXT_*` environment loading, `RUST_LOG`-aware stderr tracing,
//! and graceful OS signal lifecycle orchestration.

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use host::env::EnvVarSpec;
use host::extension::{
    OMACHINE_EXT_DATA_DIR, OMACHINE_EXT_ENDPOINT, OMACHINE_EXT_ID, OMACHINE_EXT_SOURCE_ID,
    OMACHINE_EXT_TOKEN, OMACHINE_EXT_WORKSPACE_DIR,
};
use host::process::wait_os_shutdown_signal;
use proto::event::Source;
use proto::{ExtensionId, SourceId};
use tracing_subscriber::EnvFilter;
use zeroize::Zeroizing;

use crate::ext::{ExtensionClient, ExtensionHandler};
use crate::{CancelToken, ClientConfig, OMachineClient};

/// Standard Rust tracing log-filter environment variable honored by all extension daemons.
pub const ENV_RUST_LOG: &str = "RUST_LOG";

/// Authoritative environment variable specification for every `oms-ext-<id>` daemon binary.
pub const DAEMON_ENV_SPECS: &[EnvVarSpec] = &[
    EnvVarSpec {
        name: OMACHINE_EXT_ENDPOINT,
        scope: "extension.daemon",
        default_hint: "<required>",
        sensitive: false,
        description: "Loopback HTTP(S) base URL of the supervising oms server",
    },
    EnvVarSpec {
        name: OMACHINE_EXT_TOKEN,
        scope: "extension.daemon",
        default_hint: "<required>",
        sensitive: true,
        description: "Ephemeral in-memory least-privilege bearer token minted by ExtensionHost",
    },
    EnvVarSpec {
        name: OMACHINE_EXT_ID,
        scope: "extension.daemon",
        default_hint: "<required>",
        sensitive: false,
        description: "Canonical kebab-case extension identifier from extension.toml",
    },
    EnvVarSpec {
        name: OMACHINE_EXT_SOURCE_ID,
        scope: "extension.daemon",
        default_hint: "ext:<id>",
        sensitive: false,
        description: "Authoritative SourceId bound to the ephemeral extension token",
    },
    EnvVarSpec {
        name: OMACHINE_EXT_DATA_DIR,
        scope: "extension.daemon",
        default_hint: "<required>",
        sensitive: false,
        description: "Private 0700 scratch/cache directory for this extension",
    },
    EnvVarSpec {
        name: OMACHINE_EXT_WORKSPACE_DIR,
        scope: "extension.daemon",
        default_hint: "<required>",
        sensitive: false,
        description: "Sandboxed agent workspace directory",
    },
    EnvVarSpec {
        name: ENV_RUST_LOG,
        scope: "logging",
        default_hint: "info",
        sensitive: false,
        description: "Optional tracing EnvFilter directive for extension stderr logs",
    },
];

/// Parsed, validated host-injected runtime environment for an `oms`-supervised extension daemon.
pub struct ExtensionRuntimeEnv {
    /// Loopback HTTP(S) base URL of the supervising `oms` instance.
    pub endpoint: String,
    /// Ephemeral in-memory least-privilege bearer token (zeroized on drop, redacted in `Debug`).
    pub token: Zeroizing<String>,
    /// Validated canonical [`ExtensionId`].
    pub extension_id: ExtensionId,
    /// Authoritative [`SourceId`] (`"ext:<extension_id>"`).
    pub source_id: SourceId,
    /// Private `0700` scratch directory (`<data-dir>/extensions/<id>/data`).
    pub data_dir: PathBuf,
    /// Sandboxed agent workspace directory (`<data-dir>/workspace`).
    pub workspace_dir: PathBuf,
}

impl fmt::Debug for ExtensionRuntimeEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExtensionRuntimeEnv")
            .field("endpoint", &self.endpoint)
            .field("token", &"[REDACTED]")
            .field("extension_id", &self.extension_id)
            .field("source_id", &self.source_id)
            .field("data_dir", &self.data_dir)
            .field("workspace_dir", &self.workspace_dir)
            .finish()
    }
}

impl ExtensionRuntimeEnv {
    /// Builds a ready-to-use [`OMachineClient`] authenticated with this extension's ephemeral token.
    pub fn build_client(&self) -> crate::Result<OMachineClient> {
        OMachineClient::new(ClientConfig::new(&self.endpoint, self.token.as_str()))
    }

    /// Returns the authoritative [`Source`] descriptor for registering on the Extension Plane.
    #[must_use]
    pub fn source(&self) -> Source {
        Source::new(self.source_id.clone(), "extension")
    }
}

/// Loads and validates the six `OMACHINE_EXT_*` host-injected variables via a pure injectable lookup.
pub fn load_daemon_env_from(
    lookup: impl Fn(&str) -> Option<String>,
) -> std::result::Result<ExtensionRuntimeEnv, String> {
    let endpoint = require_var(&lookup, OMACHINE_EXT_ENDPOINT)?;
    let token = Zeroizing::new(require_var(&lookup, OMACHINE_EXT_TOKEN)?);
    let raw_id = require_var(&lookup, OMACHINE_EXT_ID)?;
    let extension_id =
        ExtensionId::new(raw_id).map_err(|err| format!("invalid {OMACHINE_EXT_ID}: {err}"))?;
    let expected_source = extension_id.source_id();
    let source_id = match lookup(OMACHINE_EXT_SOURCE_ID)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
    {
        Some(raw_src) => {
            let parsed = SourceId::new(raw_src)
                .map_err(|err| format!("invalid {OMACHINE_EXT_SOURCE_ID}: {err}"))?;
            if parsed != expected_source {
                return Err(format!(
                    "{OMACHINE_EXT_SOURCE_ID} '{parsed}' does not match canonical '{expected_source}'"
                ));
            }
            parsed
        }
        None => expected_source,
    };
    let data_dir = PathBuf::from(require_var(&lookup, OMACHINE_EXT_DATA_DIR)?);
    let workspace_dir = PathBuf::from(require_var(&lookup, OMACHINE_EXT_WORKSPACE_DIR)?);

    Ok(ExtensionRuntimeEnv {
        endpoint,
        token,
        extension_id,
        source_id,
        data_dir,
        workspace_dir,
    })
}

/// Initializes compact stderr tracing using `RUST_LOG` from an injectable lookup (default `"info"`).
pub fn init_extension_tracing_from(lookup: impl Fn(&str) -> Option<String>) {
    let filter = lookup(ENV_RUST_LOG)
        .map(|raw| raw.trim().to_owned())
        .filter(|raw| !raw.is_empty())
        .and_then(|raw| EnvFilter::try_new(raw).ok())
        .unwrap_or_else(|| EnvFilter::new("info"));

    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_target(false)
        .with_env_filter(filter)
        .try_init();
}

/// Runs an [`ExtensionClient`] until an OS shutdown signal (`SIGINT` / `SIGTERM`) arrives or the
/// server permanently closes the connection.
pub async fn run_extension_daemon<H: ExtensionHandler>(
    ext_client: ExtensionClient,
    handler: Arc<H>,
) {
    let shutdown = CancelToken::new();
    let sig_shutdown = shutdown.clone();
    let sig_task = tokio::spawn(async move {
        wait_os_shutdown_signal().await;
        sig_shutdown.cancel();
    });

    ext_client.run(handler, shutdown).await;
    sig_task.abort();
}

fn require_var(
    lookup: &impl Fn(&str) -> Option<String>,
    name: &str,
) -> std::result::Result<String, String> {
    lookup(name)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .ok_or_else(|| {
            format!(
                "missing required extension environment variable '{name}' (must be launched by oms ExtensionHost)"
            )
        })
}
