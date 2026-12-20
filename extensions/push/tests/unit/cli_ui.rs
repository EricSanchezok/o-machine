// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use om_ext_push::{cli::format_status, contract::Status};
#[test]
fn terminal_summary_has_no_routes_or_endpoint() {
    let status = Status {
        relay_origin: Some("https://example.invalid".into()),
        revision: 1,
        active: 2,
        paused: 1,
    };
    assert_eq!(
        format_status(&status),
        "Relay configured · 2 active · 1 paused"
    );
}
