// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Library facade for `o-machine-server`, exposing its layered configuration system (`config`),
//! `0600` cryptographic [`Keystore`], pure component [`assembly`], embeddable [`ServerDaemon`]
//! lifecycle runtime, and modular operator [`cli`].

pub mod assembly;
pub mod cli;
pub mod config;
pub mod error;
mod fs_atomic;
pub mod keystore;
pub mod runtime;

pub use assembly::{
    AssembledOracle, PreflightReport, assemble_oracle, assemble_storage, run_preflight,
};
pub use config::{
    CONFIG_FILE_NAME, CONFIG_SCHEMA_VERSION, CliConfigOverrides, DaemonConfig, KernelSection,
    OracleSection, ProviderEntry, RouteEntry, ServerSection, StorageSection,
};
pub use error::{Result, ServerError};
pub use keystore::{
    IDENTITY_LOG_FILE, IDENTITY_PROFILE_FILE, Keystore, KeystoreLoadOutcome, LoadedIdentity,
    RotatedKeystore, SIGNING_KEY_FILE,
};
pub use runtime::{BootstrapPairing, BootstrapPairingPolicy, DaemonStartOptions, ServerDaemon};
