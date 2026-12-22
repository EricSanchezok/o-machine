// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Read only the standard extension process and companion CLI environments.

#[cfg(feature = "host")]
use sdk::daemon::ExtensionRuntimeEnv;

#[cfg(feature = "host")]
pub const ENV_SPECS: &[host::env::EnvVarSpec] = sdk::daemon::DAEMON_ENV_SPECS;

#[cfg(all(feature = "client", not(feature = "host")))]
pub const ENV_SPECS: &[host::env::EnvVarSpec] = sdk::cli::CLI_ENV_SPECS;

#[cfg(feature = "client")]
pub const CLI_ENV_SPECS: &[host::env::EnvVarSpec] = sdk::cli::CLI_ENV_SPECS;

#[cfg(feature = "host")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonAction {
    Run,
    PrintVersion,
}

#[cfg(feature = "host")]
pub fn parse_cli_action_from<I, S>(args: I) -> Result<DaemonAction, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut iter = args.into_iter();
    let _program = iter.next();
    match iter.next().as_ref().map(AsRef::as_ref) {
        None => Ok(DaemonAction::Run),
        Some("--version" | "-V") if iter.next().is_none() => Ok(DaemonAction::PrintVersion),
        Some(arg) => Err(format!(
            "unsupported argument '{arg}' (only --version / -V is supported)"
        )),
    }
}

#[cfg(feature = "host")]
pub fn parse_cli_action() -> Result<DaemonAction, String> {
    parse_cli_action_from(std::env::args())
}

#[cfg(feature = "host")]
pub fn init_tracing() {
    sdk::daemon::init_extension_tracing_from(|key| std::env::var(key).ok());
}

#[cfg(feature = "host")]
pub fn load_environment() -> Result<ExtensionRuntimeEnv, String> {
    sdk::daemon::load_daemon_env_from(|name| std::env::var(name).ok())
}

#[cfg(feature = "client")]
pub fn is_json_env_set() -> bool {
    sdk::cli::ExtensionCliTarget::is_json_env_set_from(|key| std::env::var(key).ok())
}
