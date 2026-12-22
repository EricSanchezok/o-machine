// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Foreign history never contributes a cursor, local delivery, voice request or cancel target.

use super::{enroll, host, open, operator, wait_until};
use crate::{
    harness::{TestResult, with_gateway},
    local_storage::{input, layout},
};
use o_machine_roamie_core::{
    RoamieError,
    contract::{
        chat::MessageReference,
        identifiers::{ChannelEventId, LocalMessageId},
        lifecycle::NetworkState,
    },
    runtime::RuntimeError,
    storage::LocalStore,
};
use proto::{
    SourceId,
    control::{EventAppendRequest, EventAppendRole},
    event::Part,
};
use sdk::{CreatePairingRequest, OMachineClient};
use std::sync::Arc;

async fn append(
    admin: &OMachineClient,
    source: &SourceId,
    number: u128,
) -> TestResult<ChannelEventId> {
    let receipt = admin
        .timeline()
        .append(&EventAppendRequest {
            timeline: format!("channel:{source}"),
            role: EventAppendRole::User,
            parts: vec![Part::text("private input")],
            source_id: None,
            source_kind: None,
            interrupted: false,
            idempotency_key: Some(LocalMessageId::new(number)?.idempotency_key()),
            reply_to: None,
            meta: serde_json::Map::new(),
        })
        .await?;
    Ok(ChannelEventId::new(receipt.event_id)?)
}

#[tokio::test]
async fn reading_another_device_is_scoped_read_only_and_never_merges_history() -> TestResult {
    with_gateway(|client, id| async move {
        let root = tempfile::tempdir()?;
        let dirs = layout(root.path())?;
        let runtime = open(&dirs, Arc::default(), host()).await?;
        let admin = operator(&client, &id)?;
        let desktop = SourceId::new("desktop:example")?;
        let first = append(&admin, &desktop, 1).await?;
        let second = append(&admin, &desktop, 2).await?;
        let pairing = enroll(&runtime, &admin, CreatePairingRequest::full(None)).await?;
        let session = runtime.activate(&pairing).await?;
        let before = wait_until(&runtime, |_| true).await?;
        let channels = session.other_channels().await?;
        assert!(
            channels
                .iter()
                .all(|channel| channel.identity() != pairing.channel())
        );
        let other = channels
            .iter()
            .find(|c| c.identity().source_id == desktop)
            .ok_or("missing desktop")?;
        let recent = session.read_only_page(other, None, 1).await?;
        assert_eq!(recent.channel, *other.identity());
        assert_eq!(recent.messages.len(), 1);
        assert_eq!(recent.messages[0].event_id, second);
        assert_eq!(recent.messages[0].local_message_id, None);
        assert_eq!(recent.next_before, Some(second));
        let older = session.read_only_page(other, recent.next_before, 1).await?;
        assert_eq!(older.messages[0].event_id, first);
        assert_eq!(older.next_before, None);
        let target = MessageReference {
            channel: older.channel,
            event_id: first,
        };
        let mut reply = input(LocalMessageId::new(1)?);
        reply.reply_to = Some(target.clone());
        assert_eq!(
            session.enqueue(reply, vec![]).await,
            Err(RoamieError::ChannelMismatch.into())
        );
        assert_eq!(
            session.quoted_message(target).await,
            Err(RoamieError::ChannelMismatch.into())
        );
        assert_eq!(session.snapshot().await?.chat, before.chat);
        assert!(
            LocalStore::open(&dirs)?
                .history(&pairing, None, 10)?
                .messages
                .is_empty()
        );
        session.end().await?;
        let fresh = runtime.activate(&pairing).await?;
        assert!(matches!(
            fresh.read_only_page(other, None, 1).await,
            Err(RuntimeError::Domain(RoamieError::StaleSession))
        ));
        let restricted = enroll(&runtime, &admin, CreatePairingRequest::data_only(None)).await?;
        let limited = runtime.activate(&restricted).await?;
        wait_until(&runtime, |_| true).await?;
        assert!(matches!(
            limited.other_channels().await,
            Err(RuntimeError::PermissionDenied)
        ));
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn an_offscreen_quote_remains_available_offline_without_paging_the_conversation() -> TestResult
{
    with_gateway(|client, id| async move {
        let root = tempfile::tempdir()?;
        let runtime = open(&layout(root.path())?, Arc::default(), host()).await?;
        let admin = operator(&client, &id)?;
        let pairing = enroll(&runtime, &admin, CreatePairingRequest::data_only(None)).await?;
        let first = append(&admin, &pairing.channel().source_id, 1).await?;
        for i in 2..=5 {
            append(&admin, &pairing.channel().source_id, i).await?;
        }
        let session = runtime.activate(&pairing).await?;
        wait_until(&runtime, |s| s.chat.messages.len() == 3).await?;
        let mut offline = host();
        offline.network = NetworkState::Offline;
        runtime.update_host(offline).await?;
        let before = session.snapshot().await?;
        assert!(before.chat.history.oldest_loaded_event_id > Some(first));
        let reference = MessageReference {
            channel: pairing.channel().clone(),
            event_id: first,
        };
        let quoted = session
            .quoted_message(reference)
            .await?
            .ok_or("missing offline quote")?;
        assert_eq!(quoted.event_id, first);
        assert_eq!(session.snapshot().await?, before);
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}
