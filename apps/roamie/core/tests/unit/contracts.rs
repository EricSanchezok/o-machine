// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_roamie_core::{
    RecoveryAction, RoamieError,
    contract::{
        blob::{MessageAttachment, UploadedBlob},
        chat::{ChatPart, SendMessageInput},
        events::{RoamieEvent, SessionSnapshot},
        extension::ServerCapabilities,
        identifiers::{ChannelEventId, LocalMessageId},
        oracle::ModelChoices,
        telemetry::ContextOccupancy,
    },
};
use proto::{
    BlobId, ControlActionSpec, ControlServiceSummary, InterfaceContract, TimelineContextSnapshot,
    control::ModelSnapshot,
    event::{AssistantTurn, EventKind, Part, ReasoningBlock},
};
use serde_json::{from_value, json, to_value};

use super::fixtures::{TestResult, live, reply, send, session};

#[test]
fn bridge_preserves_full_width_ids_and_rejects_ambiguous_inputs() -> TestResult {
    for raw in [1, 9_007_199_254_740_992, 9_007_199_254_740_993, u64::MAX] {
        let event_id = ChannelEventId::new(raw)?;
        let encoded = to_value(event_id)?;
        assert_eq!(encoded, raw.to_string());
        assert_eq!(from_value::<ChannelEventId>(encoded)?, event_id);
    }
    for value in [
        json!(0),
        json!(1),
        json!(""),
        json!("0"),
        json!("01"),
        json!("+1"),
        json!(" 1"),
        json!("18446744073709551616"),
    ] {
        assert!(from_value::<ChannelEventId>(value).is_err());
    }
    let input = send(LocalMessageId::new(u128::MAX)?, "hello");
    let mut json = to_value(&input)?;
    assert_eq!(json["local_message_id"], u128::MAX.to_string());
    assert_eq!(from_value::<SendMessageInput>(json.clone())?, input);
    json["machine_override"] = json!("other");
    assert!(from_value::<SendMessageInput>(json).is_err());
    Ok(())
}

#[test]
fn debug_and_notifications_omit_personal_data_while_snapshots_retain_visible_content() -> TestResult
{
    let (mut chat, id) = session()?;
    let initial = chat.version().clone();
    let local_id = LocalMessageId::new(2)?;
    let mut message = send(local_id, "private transcript");
    message.draft.attachments.push(MessageAttachment::Uploaded {
        blob: UploadedBlob {
            blob_id: BlobId::new("private-id")?,
            mime: "image/png".into(),
            name: Some("private.png".into()),
        },
    });
    assert_eq!(chat.change_since(&initial), None);
    chat.enqueue_message(message.clone(), &id)?;
    let prepared = chat.prepare_delivery(local_id, &id)?;
    chat.apply_data_frame(live(reply(&id, u64::MAX, None)), &id)?;
    let event = chat
        .change_since(&initial)
        .ok_or("missing change notification")?;
    let snapshot = chat.snapshot();
    assert_eq!(
        event,
        RoamieEvent::SnapshotChanged {
            version: snapshot.version.clone()
        }
    );
    assert_eq!(chat.change_since(&snapshot.version), None);
    let debug = format!("{snapshot:#?} {prepared:?} {event:?} {message:?}");
    assert!(!debug.contains("private"));
    assert!(!serde_json::to_string(&event)?.contains("transcript"));
    let json = to_value(&snapshot)?;
    assert_eq!(
        json["chat"]["outbox"][0]["message"]["content"]["text"],
        "private transcript"
    );
    assert_eq!(from_value::<SessionSnapshot>(json)?, snapshot);
    Ok(())
}

#[test]
fn assistant_raw_reasoning_and_unknown_structured_content_do_not_cross_into_chat() -> TestResult {
    let (mut chat, id) = session()?;
    let mut message = reply(&id, 1, None);
    message.kind = EventKind::Assistant(AssistantTurn {
        reasoning: vec![ReasoningBlock {
            text: Some("hidden reasoning".into()),
            signature: Some("hidden signature".into()),
        }],
        parts: vec![
            Part::text("visible"),
            Part::data("custom", json!({"secret":"hidden payload"})),
        ],
        calls: Vec::new(),
    });
    chat.apply_data_frame(live(message), &id)?;
    let snapshot = chat.snapshot();
    assert!(matches!(
        snapshot.chat.messages[0].parts[1],
        ChatPart::Unsupported
    ));
    let serialized = serde_json::to_string(&snapshot)?;
    assert!(serialized.contains("visible"));
    assert!(!serialized.contains("hidden"));
    Ok(())
}

#[test]
fn discovery_uses_compatible_interfaces_and_declared_actions_across_instances() -> TestResult {
    let required = InterfaceContract::parse("memory@1.1")?;
    let mut catalog = Vec::new();
    for (name, version, action) in [
        ("work", "memory@1.1", "read"),
        ("home", "memory@1.3", "read"),
        ("old", "memory@1.0", "read"),
        ("different", "memory@2.0", "read"),
        ("disabled", "memory@1.2", "write"),
    ] {
        catalog.push(ControlServiceSummary {
            namespace: name.into(),
            interface: Some(InterfaceContract::parse(version)?),
            owner: None,
            description: Some("hidden".into()),
            actions: vec![ControlActionSpec {
                name: action.into(),
                description: String::new(),
                input_schema: Some(json!({"hidden":true})),
            }],
        });
    }
    let capabilities = ServerCapabilities::from_control_catalog(&catalog);
    let providers: Vec<_> = capabilities
        .providers_for(&required, "read")
        .map(|service| service.namespace.as_str())
        .collect();
    assert_eq!(providers, ["work", "home"]);
    assert!(!serde_json::to_string(&capabilities)?.contains("hidden"));
    assert_eq!(
        ServerCapabilities::default()
            .providers_for(&required, "read")
            .count(),
        0
    );
    Ok(())
}

#[test]
fn operator_projections_exclude_context_summary_and_keep_unknown_occupancy() -> TestResult {
    let snapshot: TimelineContextSnapshot = from_value(json!({
        "timeline":"foreground","model":"fixture","estimated_tokens":17,
        "uncompacted_events":2,"compacted_through_id":13,"compacted_summary_bytes":7,
        "compacted_summary":"private",
    }))?;
    let occupancy = ContextOccupancy::from(&snapshot);
    assert_eq!(
        to_value(occupancy)?,
        json!({"usage_percent":null,"has_compacted_history":true})
    );
    let choices = ModelChoices::from(&ModelSnapshot {
        models: vec![],
        route_aliases: vec!["default".into()],
    });
    assert_eq!(choices.route_aliases, ["default"]);
    Ok(())
}

#[test]
fn errors_retain_actions_across_serialization() -> TestResult {
    for (error, recovery) in [
        (RoamieError::OperationCancelled, RecoveryAction::Ignore),
        (
            RoamieError::StorageCapacityExceeded,
            RecoveryAction::FreeStorage,
        ),
        (
            RoamieError::DeliveryOutcomeUnknown,
            RecoveryAction::ReconcileDelivery,
        ),
        (
            RoamieError::MicrophonePermissionDenied,
            RecoveryAction::RequestPermission,
        ),
        (
            RoamieError::NetworkUnavailable,
            RecoveryAction::AwaitNetwork,
        ),
        (RoamieError::StaleSession, RecoveryAction::Ignore),
    ] {
        let decoded: RoamieError = from_value(to_value(error)?)?;
        assert_eq!(decoded.recovery_action(), recovery);
    }
    Ok(())
}

#[test]
fn profile_media_and_activity_diagnostics_omit_private_identifiers_and_labels() -> TestResult {
    use o_machine_roamie_core::contract::{bot::BotActivity, machine::MachineProfile};
    let (_, id) = session()?;
    let profile = MachineProfile {
        channel: id.channel,
        display_name: "private label".into(),
        planes: proto::PlaneAccess::DATA_ONLY,
    };
    let bot = BotActivity {
        bot_id: proto::BotId::new("bot:private")?,
        name: "private name".into(),
        status: proto::store::BotStatus::Running,
        status_note: Some("private note".into()),
        updated_at_ms: 1,
    };
    let media = UploadedBlob {
        blob_id: BlobId::new("private")?,
        mime: "private mime".into(),
        name: Some("private name".into()),
    };
    let diagnostic = format!("{profile:?} {bot:?} {media:?}");
    assert!(!diagnostic.contains("private"));
    assert!(diagnostic.contains("Running"));
    Ok(())
}
