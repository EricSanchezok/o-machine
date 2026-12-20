// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Only the standard supervised extension environment. The API key comes from the OMS vault.

use host::env::EnvVarSpec;
use sdk::daemon::{DAEMON_ENV_SPECS, ExtensionRuntimeEnv, load_daemon_env_from};

pub const ENV_SPECS: &[EnvVarSpec] = DAEMON_ENV_SPECS;

pub fn load_environment() -> Result<ExtensionRuntimeEnv, &'static str> {
    load_daemon_env_from(|name| std::env::var(name).ok())
        .map_err(|_| "Speech must be started by OMS")
}
