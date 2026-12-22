// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Only the standard supervised extension environment. The API key comes from the OMS vault.

use host::env::EnvVarSpec;
use sdk::daemon::{
    DAEMON_ENV_SPECS, ExtensionRuntimeEnv, init_extension_tracing_from, load_daemon_env_from,
};

pub const ENV_SPECS: &[EnvVarSpec] = DAEMON_ENV_SPECS;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonAction {
    Run,
    PrintVersion,
}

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

pub fn parse_cli_action() -> Result<DaemonAction, String> {
    parse_cli_action_from(std::env::args())
}

pub fn init_tracing() {
    init_extension_tracing_from(|key| std::env::var(key).ok());
}

pub fn load_environment() -> Result<ExtensionRuntimeEnv, String> {
    load_daemon_env_from(|name| std::env::var(name).ok())
}
