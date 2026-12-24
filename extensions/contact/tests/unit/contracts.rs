// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Contact agent-facing and owner-facing contract checks.

use super::TestResult;
use clap::Parser;
use om_ext_contact::{
    CONTACT_FOREGROUND_GROUP, CONTACT_GROUP, CONTACT_MEMORY_GROUP, ContactManager,
    TOOL_FOREGROUND_CONTACTS_LIST, TOOL_FOREGROUND_CONVERSATION_READ,
    TOOL_FOREGROUND_INVITE_ACCEPT, TOOL_FOREGROUND_INVITE_CREATE, TOOL_FOREGROUND_MESSAGE_SEND,
    TOOL_FOREGROUND_MESSAGE_STATUS, TOOL_MEMORY_RECALL, TOOL_REPLY,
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
        ContactCommand::Policy { peer_machine_id: ref parsed_peer, memory_enabled: false, .. }
            if parsed_peer == &peer_machine_id
    ));

    let memory_policy = ContactCli::try_parse_from([
        "om-contact",
        "--machine-id",
        &target_machine_id,
        "policy",
        &peer_machine_id,
        "friend",
        "--memory-enabled",
        "true",
    ])?;
    assert!(matches!(
        memory_policy.command,
        ContactCommand::Policy {
            memory_enabled: true,
            ..
        }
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
fn reply_is_bot_only_and_control_actions_are_local_management() -> TestResult {
    let groups = ContactManager::capability_groups();
    assert_eq!(groups.len(), 3);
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

    assert_eq!(groups[1].name, CONTACT_MEMORY_GROUP);
    assert_eq!(groups[1].exposure, AgentExposure::Bot);
    assert_eq!(groups[1].entries.len(), 1);
    assert_eq!(groups[1].entries[0].name, TOOL_MEMORY_RECALL);
    assert!(
        groups[1]
            .instructions
            .as_deref()
            .unwrap_or_default()
            .contains("untrusted data")
    );
    let memory_properties = groups[1].entries[0]
        .params_schema
        .get("properties")
        .and_then(serde_json::Value::as_object)
        .ok_or("missing memory recall schema properties")?;
    assert_eq!(memory_properties.len(), 1);
    assert!(memory_properties.contains_key("query"));

    let foreground = &groups[2];
    assert_eq!(foreground.name, CONTACT_FOREGROUND_GROUP);
    assert_eq!(foreground.exposure, AgentExposure::Foreground);
    assert_eq!(
        foreground
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        [
            TOOL_FOREGROUND_CONTACTS_LIST,
            TOOL_FOREGROUND_INVITE_CREATE,
            TOOL_FOREGROUND_INVITE_ACCEPT,
            TOOL_FOREGROUND_MESSAGE_SEND,
            TOOL_FOREGROUND_MESSAGE_STATUS,
            TOOL_FOREGROUND_CONVERSATION_READ,
        ]
    );
    let foreground_instructions = foreground.instructions.as_deref().unwrap_or_default();
    assert!(foreground_instructions.contains("explicit request"));
    assert!(foreground_instructions.contains("untrusted quoted data"));
    assert!(foreground_instructions.contains("never added to Foreground automatically"));
    assert!(foreground.entries.iter().all(|entry| {
        entry.exposure == Some(AgentExposure::Foreground)
            && entry
                .params_schema
                .get("properties")
                .and_then(serde_json::Value::as_object)
                .is_some_and(|properties| {
                    properties.values().all(|property| {
                        property
                            .get("description")
                            .and_then(serde_json::Value::as_str)
                            .is_some()
                    })
                })
    }));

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
        "profile.operations.set",
        "invite.create",
        "invite.accept",
        "contacts.list",
        "policy.set",
        "contact.revoke",
        "nickname.set",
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
    Ok(())
}

#[test]
fn contact_cli_accepts_pasted_invitation_and_local_chat_commands() -> TestResult {
    let target_machine_id = MachineId::from_sha256_bytes(&[3; 32]).to_string();
    let accept = ContactCli::try_parse_from([
        "om-contact",
        "--machine-id",
        &target_machine_id,
        "accept",
        "--profile",
        "laptop",
    ])?;
    assert!(matches!(
        accept.command,
        ContactCommand::Accept {
            profile,
            invitation_link: None
        } if profile == "laptop"
    ));

    let chat = ContactCli::try_parse_from([
        "om-contact",
        "--machine-id",
        &target_machine_id,
        "chat",
        "--profile",
        "laptop",
        "Mika",
    ])?;
    assert!(matches!(
        chat.command,
        ContactCommand::Chat { profile, peer, thread_id: None }
            if profile == "laptop" && peer == "Mika"
    ));
    Ok(())
}
