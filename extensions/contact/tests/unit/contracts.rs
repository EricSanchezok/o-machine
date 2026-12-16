// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Contact agent-facing and owner-facing contract checks.

use super::TestResult;
use clap::Parser;
use om_ext_contact::{
    CONTACT_GROUP, ContactManager, TOOL_REPLY,
    cli::{ContactCli, ContactCommand},
    contract::MessageDeliveryStatus,
};
use proto::{MachineId, capability::AgentExposure};

#[test]
fn message_delivery_status_uses_stable_wire_names() -> TestResult {
    for (status, expected) in [
        (MessageDeliveryStatus::Queued, "queued"),
        (MessageDeliveryStatus::Delivered, "delivered"),
        (MessageDeliveryStatus::Rejected, "rejected"),
        (MessageDeliveryStatus::Expired, "expired"),
    ] {
        assert_eq!(serde_json::to_value(status)?, serde_json::json!(expected));
    }
    Ok(())
}

#[test]
fn policy_and_revoke_keep_peer_id_separate_from_target_machine_id() -> TestResult {
    let target_machine_id = MachineId::from_sha256_bytes(&[1; 32]).to_string();
    let peer_machine_id = MachineId::from_sha256_bytes(&[2; 32]).to_string();

    let policy = ContactCli::try_parse_from([
        "om-contact",
        "--machine-id",
        &target_machine_id,
        "policy",
        &peer_machine_id,
        "friend",
    ])?;
    assert_eq!(
        policy.target.machine_id.as_deref(),
        Some(target_machine_id.as_str())
    );
    assert!(matches!(
        policy.command,
        ContactCommand::Policy { peer_machine_id: ref parsed_peer, .. }
            if parsed_peer == &peer_machine_id
    ));

    let revoke = ContactCli::try_parse_from([
        "om-contact",
        "--machine-id",
        &target_machine_id,
        "revoke",
        &peer_machine_id,
    ])?;
    assert_eq!(
        revoke.target.machine_id.as_deref(),
        Some(target_machine_id.as_str())
    );
    assert!(matches!(
        revoke.command,
        ContactCommand::Revoke { peer_machine_id: ref parsed_peer }
            if parsed_peer == &peer_machine_id
    ));
    Ok(())
}

#[test]
fn reply_is_bot_only_and_control_actions_are_local_management() {
    let groups = ContactManager::capability_groups();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].name, CONTACT_GROUP);
    assert_eq!(groups[0].exposure, AgentExposure::Bot);
    assert_eq!(groups[0].entries.len(), 1);
    assert_eq!(groups[0].entries[0].name, TOOL_REPLY);
    assert_eq!(groups[0].requires.len(), 0);
    let instructions = groups[0].instructions.as_deref().unwrap_or_default();
    assert!(instructions.contains("{{tool:reply}}"));
    assert!(!instructions.contains("Foreground"));
    assert!(!instructions.contains("Gateway"));
    assert!(!instructions.contains("extension"));

    let services = ContactManager::control_services();
    assert_eq!(services.len(), 1);
    assert_eq!(services[0].namespace, "contact");
    let actions = services[0]
        .actions
        .iter()
        .map(|action| action.name.as_str())
        .collect::<Vec<_>>();
    for required in [
        "profile.init",
        "profile.revoke",
        "invite.create",
        "invite.accept",
        "contacts.list",
        "policy.set",
        "contact.revoke",
        "inbox.list",
    ] {
        assert!(actions.contains(&required), "missing action {required}");
    }
    assert!(!actions.contains(&"gateway.receive"));
    assert!(!actions.contains(&"gateway.redeem_invitation"));
    assert!(!actions.contains(&"client.dispatch"));

    for action in &services[0].actions {
        let Some(properties) = action
            .input_schema
            .as_ref()
            .and_then(|schema| schema.get("properties"))
            .and_then(serde_json::Value::as_object)
        else {
            continue;
        };
        for (name, property) in properties {
            assert!(
                property
                    .get("description")
                    .and_then(serde_json::Value::as_str)
                    .is_some(),
                "{}.{name} is missing a parameter description",
                action.name
            );
            if let Some(item) = property.get("items") {
                assert!(
                    item.get("description")
                        .and_then(serde_json::Value::as_str)
                        .is_some(),
                    "{}.{name} items are missing a description",
                    action.name
                );
            }
        }
    }
}
