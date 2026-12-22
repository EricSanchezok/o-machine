// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use crate::relay::parse_origin;
use proto::{ExtensionConfigSnapshot, Value};

/// Fail closed on an unset or malformed destination, including during hot reload.
pub fn relay_origin(config: &ExtensionConfigSnapshot) -> Option<String> {
    config
        .values
        .get("relay_origin")
        .and_then(Value::as_str)
        .and_then(parse_origin)
}
