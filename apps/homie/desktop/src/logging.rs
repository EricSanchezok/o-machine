// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Desktop tracing subscriber bootstrap scoped strictly to `apps/homie/desktop`.

use tracing_subscriber::EnvFilter;

/// Initializes structured tracing for the Homie desktop host using `OMACHINE_HOMIE_LOG_LEVEL`
/// (falling back safely to `info` when omitted or malformed).
pub(crate) fn init_tracing(log_level: Option<&str>) {
    let filter = log_level.map_or_else(
        || EnvFilter::new("info"),
        |level| EnvFilter::try_new(level).unwrap_or_else(|_| EnvFilter::new("info")),
    );
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}
