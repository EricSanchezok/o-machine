// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Library facade for `o-machine` (`o-machine-cli`), exposing its single authoritative environment
//! registry ([`env`]), partitioned [`ClientLayout`], multi-machine `0600` [`MachineStore`],
//! connection target resolver ([`ConnectionTarget`]), and modular operator [`cli`].

pub mod cli;
pub mod env;
pub mod error;
pub mod layout;
pub mod migrate;
pub mod store;
pub mod target;

pub use env::{
    ENV_SPECS, EnvVarSpec, EnvVarStatus, NO_COLOR, OMACHINE_ALLOW_INSECURE_HTTP, OMACHINE_CLI_DIR,
    OMACHINE_DEVICE_LABEL, OMACHINE_ENDPOINT, OMACHINE_EXT_REGISTRY, OMACHINE_JSON,
    OMACHINE_MACHINE, OMACHINE_MACHINE_ID, OMACHINE_NO_UPDATE_CHECK, OMACHINE_RELEASE_API_BASE,
    OMACHINE_RELEASE_DOWNLOAD_BASE, OMACHINE_SOURCE_ID, OMACHINE_TOKEN, TerminalGraphics,
    current_exe_dir, current_exe_path, default_cli_dir, default_device_label, detect_color_mode,
    detect_terminal_graphics, detect_terminal_graphics_from, env_status_snapshot,
    env_status_snapshot_from, find_executable_in_path, is_executable_file,
    is_update_check_disabled, is_update_check_disabled_from, resolve_home_dir,
};
pub use error::{CliError, Result};
pub use layout::{
    AGENT_SKILLS_STAMP_FILE, ClientLayout, HISTORY_FILE_NAME, MACHINES_CONFIG_FILE,
    TOKENS_DIR_NAME, UPDATE_CACHE_FILE, validate_machine_name,
};
pub use store::{
    LoadedMachine, MACHINES_SCHEMA_VERSION, MachineProfile, MachineStore, MachinesConfig,
    StoredToken,
};
pub use target::{ConnectionTarget, TargetOptions};
