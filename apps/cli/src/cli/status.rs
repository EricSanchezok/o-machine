// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Live runtime status overview command (`om status`).

use crate::cli::ui::{print_json, print_status_card};
use crate::cli::update::emit_server_skew_notice;
use crate::error::Result;
use crate::target::{ConnectionTarget, TargetOptions};

/// Queries Control Plane `"status"` and renders the live status dashboard (or JSON).
pub async fn run_status(target_opts: &TargetOptions, json_out: bool) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    let snapshot = target.client.status().await?;
    if json_out {
        print_json(&snapshot)?;
    } else {
        print_status_card(
            &target.machine_label,
            &target.client.active_endpoint(),
            target.client.active_transport(),
            &snapshot,
        );
    }
    if let Some(server_version) = &snapshot.version {
        emit_server_skew_notice(server_version, json_out);
    }
    Ok(())
}
