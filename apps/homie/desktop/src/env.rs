// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Executable environment registry for `o-machine-homie-desktop`, centralizing every process
//! `std::env` lookup and re-exporting the canonical `OMACHINE_HOMIE_*` definitions from
//! [`o_machine_homie_core::env`].

use std::path::{Path, PathBuf};

pub use o_machine_homie_core::env::{
    EnvVarSpec, OMACHINE_HOMIE_DIR, OMACHINE_HOMIE_LOG_LEVEL, OMACHINE_HOMIE_WORKSPACE_BIN,
    ResolvedHomieEnv,
};

/// Authoritative list of environment variables inspected by the `homie` desktop binary.
pub const ENV_SPECS: &[EnvVarSpec] = o_machine_homie_core::env::ENV_SPECS;

/// Resolves Homie environment settings from the active OS process environment.
pub fn resolve_process_env() -> ResolvedHomieEnv {
    o_machine_homie_core::env::resolve_env_from(|key| std::env::var(key).ok())
}

/// Returns the parent directory of the running `homie` executable for sibling sidecar discovery.
pub fn current_exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
}

/// Returns `true` when the standard `NO_COLOR` process environment flag is present.
pub fn no_color_enabled() -> bool {
    std::env::var_os("NO_COLOR").is_some()
}
