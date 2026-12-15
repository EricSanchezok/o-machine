// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single authoritative registry for process environment access in Contact.

#[cfg(any(feature = "host", feature = "client"))]
use std::path::PathBuf;

pub use host::env::EnvVarSpec;
#[cfg(feature = "client")]
use host::extension::OMACHINE_CLI_ENV_DIR;
#[cfg(feature = "client")]
use host::theme::{ColorMode, detect_color_mode_from};
#[cfg(feature = "client")]
pub use sdk::cli::CLI_ENV_SPECS;
#[cfg(feature = "client")]
use sdk::cli::ExtensionCliTarget;
#[cfg(feature = "host")]
pub use sdk::daemon::DAEMON_ENV_SPECS;

pub const OMACHINE_CONTACT_ENDPOINT: &str = "OMACHINE_CONTACT_ENDPOINT";
pub const OMACHINE_CONTACT_TOKEN: &str = "OMACHINE_CONTACT_TOKEN";
pub const OMACHINE_CONTACT_TOKEN_FILE: &str = "OMACHINE_CONTACT_TOKEN_FILE";
pub const OMACHINE_CONTACT_SOURCE_ID: &str = "OMACHINE_CONTACT_SOURCE_ID";
pub const OMACHINE_CONTACT_DATA_DIR: &str = "OMACHINE_CONTACT_DATA_DIR";

#[cfg(feature = "host")]
pub const CONTACT_ENV_SPECS: &[EnvVarSpec] = &[
    EnvVarSpec {
        name: OMACHINE_CONTACT_ENDPOINT,
        scope: "contact.sidecar",
        default_hint: "<unset; supervised mode preferred>",
        sensitive: false,
        description: "O-Machine HTTPS endpoint for standalone Contact extension mode",
    },
    EnvVarSpec {
        name: OMACHINE_CONTACT_TOKEN,
        scope: "contact.sidecar",
        default_hint: "<unset>",
        sensitive: true,
        description: "O-Machine Extension Plane token for standalone Contact mode",
    },
    EnvVarSpec {
        name: OMACHINE_CONTACT_TOKEN_FILE,
        scope: "contact.sidecar",
        default_hint: "<unset>",
        sensitive: false,
        description: "Private file containing the standalone Extension Plane token",
    },
    EnvVarSpec {
        name: OMACHINE_CONTACT_SOURCE_ID,
        scope: "contact.sidecar",
        default_hint: "ext:contact",
        sensitive: false,
        description: "Authoritative extension SourceId",
    },
    EnvVarSpec {
        name: OMACHINE_CONTACT_DATA_DIR,
        scope: "contact.sidecar",
        default_hint: "~/.o-machine-contact",
        sensitive: false,
        description: "Private Contact database directory",
    },
];

#[cfg(all(feature = "host", feature = "client"))]
const COMBINED_ENV_SPECS: [EnvVarSpec;
    DAEMON_ENV_SPECS.len() + CONTACT_ENV_SPECS.len() + CLI_ENV_SPECS.len() - 1] = {
    const fn str_eq(left: &str, right: &str) -> bool {
        let left = left.as_bytes();
        let right = right.as_bytes();
        if left.len() != right.len() {
            return false;
        }
        let mut index = 0;
        while index < left.len() {
            if left[index] != right[index] {
                return false;
            }
            index += 1;
        }
        true
    }

    let mut output = [CONTACT_ENV_SPECS[0];
        DAEMON_ENV_SPECS.len() + CONTACT_ENV_SPECS.len() + CLI_ENV_SPECS.len() - 1];
    let mut output_index = 0;
    let mut daemon_index = 0;
    while daemon_index < DAEMON_ENV_SPECS.len() {
        output[output_index] = DAEMON_ENV_SPECS[daemon_index];
        output_index += 1;
        daemon_index += 1;
    }
    let mut contact_index = 0;
    while contact_index < CONTACT_ENV_SPECS.len() {
        output[output_index] = CONTACT_ENV_SPECS[contact_index];
        output_index += 1;
        contact_index += 1;
    }
    let mut client_index = 0;
    while client_index < CLI_ENV_SPECS.len() {
        if !str_eq(
            CLI_ENV_SPECS[client_index].name,
            host::extension::OMACHINE_EXT_ID,
        ) {
            output[output_index] = CLI_ENV_SPECS[client_index];
            output_index += 1;
        }
        client_index += 1;
    }
    output
};

#[cfg(all(feature = "host", not(feature = "client")))]
const HOST_ONLY_ENV_SPECS: [EnvVarSpec; DAEMON_ENV_SPECS.len() + CONTACT_ENV_SPECS.len()] = {
    let mut output = [CONTACT_ENV_SPECS[0]; DAEMON_ENV_SPECS.len() + CONTACT_ENV_SPECS.len()];
    let mut index = 0;
    while index < DAEMON_ENV_SPECS.len() {
        output[index] = DAEMON_ENV_SPECS[index];
        index += 1;
    }
    let mut contact_index = 0;
    while contact_index < CONTACT_ENV_SPECS.len() {
        output[index] = CONTACT_ENV_SPECS[contact_index];
        index += 1;
        contact_index += 1;
    }
    output
};

/// Authoritative environment registry for the binaries enabled in this build.
#[cfg(all(feature = "host", feature = "client"))]
pub const ENV_SPECS: &[EnvVarSpec] = &COMBINED_ENV_SPECS;
/// Authoritative environment registry for `oms-ext-contact`.
#[cfg(all(feature = "host", not(feature = "client")))]
pub const ENV_SPECS: &[EnvVarSpec] = &HOST_ONLY_ENV_SPECS;
/// Authoritative environment registry for `om-contact`.
#[cfg(all(feature = "client", not(feature = "host")))]
pub const ENV_SPECS: &[EnvVarSpec] = CLI_ENV_SPECS;
/// Empty environment registry when this crate is built without either binary feature.
#[cfg(not(any(feature = "host", feature = "client")))]
pub const ENV_SPECS: &[EnvVarSpec] = &[];

#[cfg(feature = "host")]
pub fn has_supervised_env() -> bool {
    std::env::var(host::extension::OMACHINE_EXT_ENDPOINT)
        .is_ok_and(|value| !value.trim().is_empty())
        && std::env::var(host::extension::OMACHINE_EXT_TOKEN)
            .is_ok_and(|value| !value.trim().is_empty())
}

#[cfg(feature = "host")]
pub fn load_supervised_env() -> std::result::Result<sdk::daemon::ExtensionRuntimeEnv, String> {
    sdk::daemon::load_daemon_env_from(|key| std::env::var(key).ok())
}

#[cfg(feature = "host")]
pub fn init_tracing() {
    sdk::daemon::init_extension_tracing_from(|key| {
        std::env::var(key)
            .ok()
            .filter(|value| !value.trim().is_empty())
            .or_else(|| (key == "RUST_LOG").then(|| "info".to_owned()))
    });
}

#[cfg(feature = "host")]
pub fn default_data_dir() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|value| !value.is_empty())
        .map_or_else(
            || PathBuf::from(".o-machine-contact"),
            |home| PathBuf::from(home).join(".o-machine-contact"),
        )
}

#[cfg(feature = "client")]
pub fn config_dir() -> PathBuf {
    std::env::var_os(OMACHINE_CLI_ENV_DIR)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .filter(|value| !value.is_empty())
                .map(|home| PathBuf::from(home).join(".o-machine"))
        })
        .unwrap_or_else(|| PathBuf::from(".o-machine"))
}

#[cfg(feature = "client")]
pub fn json_output(target: &ExtensionCliTarget) -> bool {
    target.is_json(ExtensionCliTarget::is_json_env_set_from(|key| {
        std::env::var(key).ok()
    }))
}

#[cfg(feature = "client")]
pub fn detect_color_mode() -> ColorMode {
    detect_color_mode_from(std::env::var_os(host::env::NO_COLOR).is_some())
}
