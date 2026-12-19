// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_roamie_core::{
    RecoveryAction, RoamieError,
    contract::{
        connection::{AuthenticationState, ConnectionState},
        identifiers::{LocalMessageId, SessionGeneration},
        lifecycle::NetworkState,
        machine::{ChannelIdentity, PairingPreview},
    },
    layout::RoamieLayout,
};
use proto::{
    MachineId, SourceId,
    pairing::{PAIRING_TICKET_VERSION, PairingTicket},
};

use super::fixtures::{TestResult, live, online, reply, send, session};

#[test]
fn returning_to_a_machine_cannot_reactivate_earlier_callbacks() -> TestResult {
    let (mut chat, original) = session()?;
    let other = original.successor(ChannelIdentity {
        machine_id: MachineId::from_sha256_bytes(&[2; 32]),
        source_id: original.channel.source_id.clone(),
    })?;
    assert_eq!(
        chat.reconnect(other.clone(), online()),
        Err(RoamieError::ChannelMismatch)
    );
    let current = other.successor(original.channel.clone())?;
    chat.reconnect(current.clone(), online())?;
    let before = chat.snapshot();
    for stale in [&original, &other] {
        assert_eq!(
            chat.apply_data_frame(live(reply(stale, 3, None)), stale),
            Err(RoamieError::StaleSession)
        );
        assert_eq!(
            chat.update_environment(online(), stale),
            Err(RoamieError::StaleSession)
        );
    }
    assert_eq!(
        chat.reconnect(original, online()),
        Err(RoamieError::StaleSession)
    );
    assert_eq!(chat.snapshot(), before);
    Ok(())
}

#[test]
fn channels_on_one_machine_and_exhausted_generations_are_distinct() -> TestResult {
    let (mut chat, mut current) = session()?;
    let sibling = current.successor(ChannelIdentity {
        machine_id: current.channel.machine_id.clone(),
        source_id: SourceId::new("desktop:other")?,
    })?;
    assert_eq!(
        chat.reconnect(sibling, online()),
        Err(RoamieError::ChannelMismatch)
    );
    current.generation = SessionGeneration::new(u64::MAX)?;
    assert_eq!(
        current.successor(current.channel.clone()),
        Err(RoamieError::CounterExhausted)
    );
    Ok(())
}

#[test]
fn authentication_recovery_requires_new_evidence() -> TestResult {
    for (authentication, error, recovery) in [
        (
            AuthenticationState::Expired,
            RoamieError::AuthenticationExpired,
            RecoveryAction::Reauthenticate,
        ),
        (
            AuthenticationState::Revoked,
            RoamieError::TokenRevoked,
            RecoveryAction::PairAgain,
        ),
        (
            AuthenticationState::IdentityMismatch,
            RoamieError::MachineIdentityMismatch,
            RecoveryAction::VerifyMachineIdentity,
        ),
    ] {
        let (mut chat, current) = session()?;
        let mut environment = online();
        environment.authentication = authentication;
        chat.update_environment(environment, &current)?;
        assert_eq!(
            chat.enqueue_message(send(LocalMessageId::new(1)?, "hello"), &current),
            Err(error)
        );
        let mut offline = environment;
        offline.network = NetworkState::Offline;
        chat.update_environment(offline, &current)?;
        assert_eq!(chat.environment().authentication, authentication);
        assert_eq!(chat.update_environment(online(), &current), Err(error));
        assert_eq!(error.recovery_action(), recovery);
        let result = chat.reconnect(current.successor(current.channel.clone())?, online());
        if authentication == AuthenticationState::Expired {
            assert_eq!(result, Ok(None));
        } else {
            assert_eq!(result, Err(error));
        }
    }
    Ok(())
}

#[test]
fn offline_queue_and_independent_signal_connectivity() -> TestResult {
    let (mut chat, id) = session()?;
    let mut environment = online();
    environment.network = NetworkState::Offline;
    chat.update_environment(environment, &id)?;
    let local_id = LocalMessageId::new(92)?;
    chat.enqueue_message(send(local_id, "message"), &id)?;
    assert_eq!(
        chat.prepare_delivery(local_id, &id),
        Err(RoamieError::NetworkUnavailable)
    );
    environment.network = NetworkState::Online;
    environment.signal = ConnectionState::Reconnecting;
    chat.update_environment(environment, &id)?;
    chat.prepare_delivery(local_id, &id)?;
    environment.planes.data = false;
    chat.update_environment(environment, &id)?;
    assert_eq!(
        chat.enqueue_message(send(LocalMessageId::new(93)?, "write"), &id),
        Err(RoamieError::ReadOnlyChannel)
    );
    Ok(())
}

#[test]
fn ticket_preview_contains_neither_secret_nor_endpoint() -> TestResult {
    let ticket = PairingTicket {
        version: PAIRING_TICKET_VERSION,
        machine_id: MachineId::from_sha256_bytes(&[4; 32]),
        endpoints: vec!["https://private.invalid".into()],
        code: "fixture-private-code".into(),
        expires_at: 100,
    };
    let uri = ticket.to_uri()?;
    let preview = PairingPreview::from_uri(&uri, 99)?;
    assert_eq!(preview.machine_id, ticket.machine_id);
    let serialized = serde_json::to_value(&preview)?;
    assert_eq!(
        serialized,
        serde_json::json!({"machine_id": ticket.machine_id, "expires_at_ms": 100})
    );
    assert!(!format!("{preview:?}").contains("private"));
    assert_eq!(
        PairingPreview::from_uri(&uri, 100),
        Err(RoamieError::PairingTicketExpired)
    );
    assert_eq!(
        PairingPreview::from_uri("om://p/invalid!", 0),
        Err(RoamieError::InvalidPairingTicket)
    );
    Ok(())
}

#[test]
fn clearing_cache_cannot_remove_durable_attachments_by_path_overlap() -> TestResult {
    let base = if cfg!(windows) {
        std::path::PathBuf::from(r"C:\mobile")
    } else {
        std::path::PathBuf::from("/mobile")
    };
    let cache = base.join("cache");
    let data = base.join("data");
    let logs = base.join("logs");
    let layout = RoamieLayout::new(data.clone(), cache.clone(), logs.clone())?;
    assert_eq!(layout.data_directory(), data);
    for invalid in [
        base,
        cache.clone(),
        cache.join("outbox"),
        data.join("../cache"),
        "relative".into(),
    ] {
        assert!(matches!(
            RoamieLayout::new(invalid, cache.clone(), logs.clone()),
            Err(RoamieError::InvalidDirectoryLayout)
        ));
    }
    Ok(())
}
