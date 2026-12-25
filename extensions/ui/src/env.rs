// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The extension needs only the supervisor's standard environment.
use sdk::daemon::{
    DAEMON_ENV_SPECS, ExtensionRuntimeEnv, init_extension_tracing_from, load_daemon_env_from,
};

pub const ENV_SPECS: &[::host::env::EnvVarSpec] = DAEMON_ENV_SPECS;

pub fn launch_environment() -> Result<Option<ExtensionRuntimeEnv>, String> {
    let mut args = std::env::args().skip(1);
    match (args.next().as_deref(), args.next()) {
        (None, None) => {
            init_extension_tracing_from(|key| std::env::var(key).ok());
            load_daemon_env_from(|key| std::env::var(key).ok()).map(Some)
        }
        (Some("--version" | "-V"), None) => Ok(None),
        _ => Err("Only --version or -V is supported.".into()),
    }
}
