// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use crate::contract::Status;

pub fn format_status(status: &Status) -> String {
    let relay = if status.relay_origin.is_some() {
        "configured"
    } else {
        "disabled"
    };
    format!(
        "Relay {relay} · {} active · {} paused",
        status.active, status.paused
    )
}
