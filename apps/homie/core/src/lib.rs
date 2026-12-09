// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure-Rust, zero-GUI domain core for O-Machine's first-party desktop companion (`apps/homie`).
//!
//! Owns canonical environment configuration ([`env`]), partitioned local paths ([`layout`]),
//! typed Rust ↔ TypeScript contracts ([`contract`]), deterministic companion state reduction and
//! placeholder runtime services ([`runtime`]), and local persistence boundaries ([`store`]).

pub mod contract;
pub mod env;
pub mod error;
pub mod layout;
pub mod runtime;
pub mod store;

pub use env::{
    ENV_SPECS, EnvVarSpec, OMACHINE_ALLOW_INSECURE_HTTP, OMACHINE_ENDPOINT, OMACHINE_HOMIE_DIR,
    OMACHINE_HOMIE_LOG_LEVEL, OMACHINE_HOMIE_WORKSPACE_BIN, OMACHINE_TOKEN, ResolvedHomieEnv,
    default_homie_dir, resolve_env_from, resolve_process_env,
};
pub use error::{HomieError, Result};
pub use layout::{
    HomieLayout, MACHINES_CONFIG_FILE, SETTINGS_FILE_NAME, TOKENS_DIR_NAME, WORKSPACE_DIR_NAME,
};
pub use runtime::{ForegroundActivity, HomieRuntime, RuntimeSignals, reduce_avatar_intent};
pub use store::HomieStore;
