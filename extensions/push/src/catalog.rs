// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use crate::contract::{self, INTERFACE};
use proto::{
    ContractVersion, ControlActionSpec, ControlServiceSpec, InterfaceContract, SignalContract,
    event::Source,
    signal::{SignalFilter, SignalSpec, SignalTopic},
    wire::ExtensionRegistration,
};
use serde_json::json;

fn actions() -> Vec<ControlActionSpec> {
    let properties = [
        (
            contract::STATUS,
            "Inspect deployment and count registrations owned by this source",
            vec![],
        ),
        (
            contract::REGISTER,
            "Register a verified relay grant or renew this installation",
            vec![
                "installation",
                "grant",
                "hint_key",
                "preferences",
                "relay_origin",
                "expires_at_ms",
                "foreground",
            ],
        ),
        (
            contract::UPDATE,
            "Change notification preferences for the proven installation",
            vec!["proof", "preferences"],
        ),
        (
            contract::PRESENCE,
            "Confirm foreground or release the foreground lease",
            vec!["proof", "sequence", "foreground"],
        ),
        (
            contract::RESOLVE,
            "Consume one unexpired receipt on the original installation",
            vec!["proof", "receipt"],
        ),
        (
            contract::REMOVE,
            "Remove a registration and retire its receipts",
            vec!["registration", "installation"],
        ),
        (
            contract::TEST_CONFIG,
            "Check connectivity to the configured relay",
            vec![],
        ),
    ];
    properties
        .into_iter()
        .map(|(action, description, fields)| {
            let mut properties = serde_json::Map::new();
            for name in &fields {
                let schema = match *name {
                    "preferences" | "grant" | "proof" => json!({"type":"object"}),
                    "sequence" | "expires_at_ms" => json!({"type":"integer","minimum":0}),
                    "foreground" => json!({"type":"boolean"}),
                    "relay_origin" => json!({"type":"string","maxLength":512}),
                    "hint_key" | "installation" => {
                        json!({"type":"string","minLength":43,"maxLength":43})
                    }
                    _ => json!({"type":"string","minLength":22,"maxLength":22}),
                };
                properties.insert((*name).to_owned(), schema);
            }
            if action == contract::TEST_CONFIG {
                properties.insert(
                    "config_revision".into(),
                    json!({"type":"integer","minimum":0}),
                );
            }
            if action == contract::REGISTER {
                properties.insert(
                    "previous".into(),
                    json!({"type":["string","null"],"maxLength":22}),
                );
            }
            ControlActionSpec::new(action, description).with_input_schema(json!({
                "type": "object",
                "properties": properties,
                "required": fields,
                "additionalProperties": false
            }))
        })
        .collect()
}

pub(crate) fn registration(source: &Source, namespace: &str) -> ExtensionRegistration {
    let mut service = ControlServiceSpec::new(namespace)
        .with_description("Private mobile alerts for paired installations")
        .with_actions(actions());
    service.interface = InterfaceContract::parse(INTERFACE).ok();
    let mut changed = SignalSpec::new(format!("{namespace}.changed"))
        .with_description("A registration changed. Refresh only the current installation.")
        .with_payload_schema(json!({"type":"object","additionalProperties":false,"properties":{}}));
    if let Ok(contract) = SignalContract::new("push", ContractVersion::new(1, 0)) {
        changed = changed.with_contract(contract);
    }
    ExtensionRegistration::new(source.clone())
        .with_name("Push")
        .with_description(env!("CARGO_PKG_DESCRIPTION"))
        .with_version(env!("CARGO_PKG_VERSION"))
        .with_platform(proto::current_platform_target())
        .with_signal_filter(SignalFilter::topics([
            SignalTopic::Events,
            SignalTopic::Turns,
            SignalTopic::Bots,
            SignalTopic::Auth,
        ]))
        .with_signal_specs(vec![changed])
        .with_control_services(vec![service])
}
