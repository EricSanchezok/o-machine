// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Read only the standard extension process and companion CLI environments.

#[cfg(feature = "host")]
use sdk::daemon::ExtensionRuntimeEnv;

#[cfg(feature = "host")]
pub const ENV_SPECS: &[host::env::EnvVarSpec] = sdk::daemon::DAEMON_ENV_SPECS;

#[cfg(feature = "cli")]
pub const CLI_ENV_SPECS: &[host::env::EnvVarSpec] = sdk::cli::CLI_ENV_SPECS;

#[cfg(feature = "host")]
pub fn load_environment() -> Result<ExtensionRuntimeEnv, &'static str> {
    sdk::daemon::load_daemon_env_from(|name| std::env::var(name).ok())
        .map_err(|_| "Push must be started by OMS")
}

#[cfg(feature = "cli")]
pub fn is_json_env_set() -> bool {
    sdk::cli::ExtensionCliTarget::is_json_env_set_from(|key| std::env::var(key).ok())
}
