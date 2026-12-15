// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Library facade for `o-machine-server`, exposing its single authoritative environment registry
//! ([`env`]), partitioned [`ServerLayout`], layered configuration (`config`), unified rolling
//! [`logging`], `0600` cryptographic [`Keystore`], pure component [`assembly`], embeddable
//! [`ServerDaemon`] lifecycle runtime, and modular operator [`cli`].

pub mod assembly;
pub mod cli;
pub mod config;
pub mod env;
pub mod error;
pub mod extensions;
pub mod host_control;
pub mod keystore;
pub mod layout;
pub mod logging;
pub mod migrate;
pub mod oracle_host;
pub mod runtime;
pub mod secrets_env;
pub mod self_ops;

pub use assembly::{
    AssembledOracle, BaselineProvider, OracleBaseline, PreflightReport, assemble_oracle,
    assemble_oracle_with_overlay, assemble_storage, preflight_from_active_router, run_preflight,
};
pub use config::{
    CONFIG_FILE_NAME, CONFIG_SCHEMA_VERSION, CliConfigOverrides, DEFAULT_BIND,
    DEFAULT_LOG_FILE_PREFIX, DEFAULT_LOG_LEVEL, DEFAULT_MODEL, DaemonConfig, ExtensionsSection,
    ExternalExtensionEntry, FileLoggingSection, KernelSection, LogFormat, LogRotation,
    LoggingSection, OracleSection, ProviderEntry, RouteEntry, SelfOpsSection, ServerSection,
    StorageSection, WorkspaceSection,
};
pub use env::{
    ENV_SPECS, EnvSource, EnvVarSpec, EnvVarStatus, ExtensionHostEnv, ProviderEnvStatus,
    SecretEnvOverlay, TerminalGraphics, custom_provider_env_var, detect_color_mode,
    detect_terminal_graphics, detect_terminal_graphics_from, upsert_secrets_env_atomic,
};
pub use error::{Result, ServerError};
pub use extensions::{ExtensionHost, ExtensionHostConfig, RemoteBundleFetchPolicy};
pub use host_control::HostControlService;
pub use keystore::{
    IDENTITY_LOG_FILE, IDENTITY_PROFILE_FILE, Keystore, KeystoreLoadOutcome, LoadedIdentity,
    RotatedKeystore, SIGNING_KEY_FILE,
};
pub use layout::{
    BACKUPS_DIR_NAME, EXTENSIONS_DIR_NAME, IDENTITY_DIR_NAME, InstanceLock, InstanceLockStatus,
    LOGS_DIR_NAME, SECRETS_DIR_NAME, SECRETS_ENV_FILE_NAME, SELF_OPS_DIR_NAME, STORAGE_DIR_NAME,
    ServerLayout, VAULT_KEY_FILE_NAME, WORKSPACE_DIR_NAME,
};
pub use logging::{LogGuard, init_cli_logging, init_daemon_logging};
pub use migrate::{ServerMigrationReport, prepare_server_data_dir};
pub use oracle_host::OracleHost;
pub use runtime::{DaemonStartOptions, ServerDaemon, StartupPairing, StartupPairingPolicy};
