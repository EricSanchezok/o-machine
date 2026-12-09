// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Executable environment registry for `o-machine-homie-desktop`, re-exporting the canonical
//! `OMACHINE_HOMIE_*` definitions from [`o_machine_homie_core::env`].

pub use o_machine_homie_core::env::{
    EnvVarSpec, OMACHINE_ALLOW_INSECURE_HTTP, OMACHINE_ENDPOINT, OMACHINE_HOMIE_DIR,
    OMACHINE_HOMIE_LOG_LEVEL, OMACHINE_HOMIE_WORKSPACE_BIN, OMACHINE_TOKEN, ResolvedHomieEnv,
    resolve_process_env,
};

/// Authoritative list of environment variables inspected by the `homie` desktop binary.
pub const ENV_SPECS: &[EnvVarSpec] = o_machine_homie_core::env::ENV_SPECS;
