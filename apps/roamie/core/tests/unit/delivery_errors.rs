// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::fixtures::{TestResult, ack, awaiting_ack, echo, live, online, send, session};
use o_machine_roamie_core::{
    ChatSession, RoamieError,
    contract::{
        delivery::{DeliveryFailure, MessageDeliveryState},
        identifiers::LocalMessageId,
        voice::VoiceSnapshot,
    },
};
use proto::{
    Priority, StreamFrame,
    wire::{DataClientFrame, DataServerFrame},
};

fn error(code: &str, retryable: bool) -> DataServerFrame {
    DataServerFrame::Stream {
        turn_id: 0,
        frame: StreamFrame::Error {
            code: code.to_owned(),
            message: "private".into(),
            retryable,
        },
    }
}

#[test]
fn ambiguous_failure_preserves_every_intent_and_fences_the_connection() -> TestResult {
    let (mut chat, id) = session()?;
    let first = LocalMessageId::new(11)?;
    let second = LocalMessageId::new(12)?;
    for local in [first, second] {
        chat.enqueue_message(send(local, "sent"), &id)?;
        chat.prepare_delivery(local, &id)?;
    }
    chat.apply_data_frame(error("invalid_argument", false), &id)?;
    assert!(chat.delivery_requires_reconnect());
    assert!(
        chat.outbox_entries()
            .all(|entry| entry.delivery == MessageDeliveryState::OutcomeUnknown)
    );
    assert_eq!(
        chat.prepare_delivery(second, &id),
        Err(RoamieError::DeliveryReconciliationRequired)
    );
    chat.apply_data_frame(ack(first, 31), &id)?;
    assert!(matches!(
        chat.outbox_entries().next().map(|entry| entry.delivery),
        Some(MessageDeliveryState::Acknowledged { .. })
    ));
    let next = id.successor(id.channel.clone())?;
    chat.reconnect(next.clone(), online())?;
    assert!(!chat.delivery_requires_reconnect());
    let retry = chat.prepare_delivery(second, &next)?;
    assert_eq!(
        chat.apply_data_frame(error("invalid_argument", false), &id),
        Err(RoamieError::StaleSession)
    );
    chat.record_delivery_failure(&retry.attempt, DeliveryFailure::Rejected)?;
    assert_eq!(
        chat.discard_unsent_message(second, &next),
        Err(RoamieError::InvalidTransition)
    );
    Ok(())
}

#[test]
fn only_definite_rejection_ends_a_voice_wait_and_allows_discard() -> TestResult {
    let (mut chat, id) = awaiting_ack()?;
    assert_eq!(
        chat.apply_data_frame(error("invalid_argument", false), &id)?,
        Some(o_machine_roamie_core::contract::voice::VoiceEffect::StopAudio)
    );
    assert_eq!(chat.voice_snapshot(), VoiceSnapshot::default());
    chat.discard_unsent_message(LocalMessageId::new(700)?, &id)?;
    assert_eq!(
        chat.apply_data_frame(error("invalid_argument", false), &id),
        Err(RoamieError::UnattributedDataError)
    );
    Ok(())
}

#[test]
fn retryable_unknown_and_already_observed_sends_never_register_as_refused() -> TestResult {
    for (code, retryable, observed) in [
        ("invalid_argument", true, false),
        ("unknown", false, false),
        ("invalid_argument", false, true),
    ] {
        let (mut chat, id) = awaiting_ack()?;
        let local = LocalMessageId::new(700)?;
        if observed {
            chat.apply_data_frame(live(echo(&id, 11, local)), &id)?;
        }
        chat.apply_data_frame(error(code, retryable), &id)?;
        assert!(chat.delivery_requires_reconnect());
        assert_eq!(
            chat.discard_unsent_message(local, &id),
            Err(RoamieError::InvalidTransition)
        );
        assert_eq!(
            chat.snapshot().chat.outbox[0].delivery,
            MessageDeliveryState::OutcomeUnknown
        );
    }
    Ok(())
}

#[test]
fn urgent_priority_survives_recovery_and_missing_legacy_fields_default_to_high() -> TestResult {
    let (mut chat, id) = session()?;
    let local = LocalMessageId::new(1)?;
    let mut input = send(local, "urgent");
    input.priority = Priority::Urgent;
    chat.enqueue_message(input, &id)?;
    let first = chat.prepare_delivery(local, &id)?;
    assert!(matches!(
        first.frame,
        DataClientFrame::Send {
            priority: Priority::Urgent,
            ..
        }
    ));
    let state = chat.recovery_state();
    let mut legacy = serde_json::to_value(&state)?;
    legacy["outbox"][0]["message"]
        .as_object_mut()
        .ok_or("message")?
        .remove("priority");
    for (recovery, expected) in [
        (state, Priority::Urgent),
        (serde_json::from_value(legacy)?, Priority::High),
    ] {
        let next = id.successor(id.channel.clone())?;
        let mut fresh = ChatSession::recover(recovery, next.clone(), online())?;
        assert!(matches!(
            fresh.prepare_delivery(local, &next)?.frame,
            DataClientFrame::Send { priority, .. } if priority == expected
        ));
    }
    Ok(())
}

#[test]
fn an_abandoned_attempt_prevents_misattributing_a_delayed_negative_response() -> TestResult {
    let (mut chat, id) = session()?;
    let first = LocalMessageId::new(5)?;
    let second = LocalMessageId::new(6)?;
    chat.enqueue_message(send(first, "one"), &id)?;
    let original = chat.prepare_delivery(first, &id)?;
    chat.record_delivery_failure(&original.attempt, DeliveryFailure::OutcomeUnknown)?;
    chat.enqueue_message(send(second, "two"), &id)?;
    chat.prepare_delivery(second, &id)?;
    chat.apply_data_frame(error("invalid_argument", false), &id)?;
    assert!(chat.delivery_requires_reconnect());
    assert!(
        chat.outbox_entries()
            .all(|entry| entry.delivery == MessageDeliveryState::OutcomeUnknown)
    );
    Ok(())
}
