// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use om_ext_push::{
    contract::{Presence, Register, Resolve},
    crypto::{OpaqueId, Secret},
};
use serde_json::json;

#[test]
fn commands_cannot_supply_an_actor_or_navigation_target() {
    let proof = json!({"registration":OpaqueId::random(),"installation":Secret::generate()});
    let valid = json!({"proof":proof,"receipt":OpaqueId::random()});
    assert!(serde_json::from_value::<Resolve>(valid.clone()).is_ok());
    for forbidden in [
        "bot_id",
        "machine_id",
        "event_id",
        "source_id",
        "destination",
    ] {
        let mut injected = valid.clone();
        injected[forbidden] = json!("other");
        assert!(serde_json::from_value::<Resolve>(injected).is_err());
    }
    assert!(serde_json::from_value::<Presence>(json!({"proof":proof,"foreground":true})).is_err());
    assert!(serde_json::from_value::<Register>(json!({"token":"opaque"})).is_err());
}
