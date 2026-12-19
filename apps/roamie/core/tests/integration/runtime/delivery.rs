// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The runtime must preserve the message's original meaning across HTTP and Data Plane work.

use super::{enroll, host, open, operator, wait_until};
use crate::{
    harness::{DeviceVault, TestResult, online, with_gateway},
    local_storage::{input, layout, register},
};
use o_machine_roamie_core::{
    contract::{
        blob::MessageAttachment,
        chat::{ChatPart, MessageReference},
        connection::ConnectionState,
        delivery::MessageDeliveryState,
        identifiers::{ChannelEventId, LocalAttachmentId, LocalMessageId},
        lifecycle::NetworkState,
    },
    runtime::RuntimeError,
    storage::{CredentialKind, LocalStore, SecretBytes, StagedAttachment},
};
use proto::wire::DataServerFrame;
use sdk::CreatePairingRequest;
use std::sync::Arc;

#[tokio::test]
async fn multiple_upload_batches_preserve_draft_order_and_cached_bytes_work_offline() -> TestResult
{
    with_gateway(|client, id| async move {
        let root = tempfile::tempdir()?;
        let dirs = layout(root.path())?;
        let admin = operator(&client, &id)?;
        let runtime = open(&dirs, Arc::default(), host()).await?;
        let pairing = enroll(&runtime, &admin, CreatePairingRequest::full(None)).await?;
        let session = runtime.activate(&pairing).await?;
        wait_until(&runtime, |s| {
            s.environment.signal == ConnectionState::Connected
        })
        .await?;
        let mut changes = runtime.subscribe();
        changes
            .wait_for(|s| s.bot_revision > 0 || s.signal_error.is_some())
            .await?;
        assert_eq!(runtime.status().signal_error, None);
        assert!(session.bot_activity().await?.is_empty());
        session.discover_services().await?;
        session.model_choices().await?;
        session.context_occupancy().await?;
        let local = LocalMessageId::new(1)?;
        let mut draft = input(local);
        let mut media = Vec::new();
        for sequence in 1..=6u8 {
            let attachment_id = LocalAttachmentId::new(u128::from(sequence))?;
            draft
                .draft
                .attachments
                .push(MessageAttachment::Staged { attachment_id });
            media.push(StagedAttachment {
                local_message_id: local,
                attachment_id,
                mime: "application/octet-stream".into(),
                name: Some(format!("part-{sequence}")),
                content: vec![sequence; 1024 * usize::from(7 - sequence)],
            });
        }
        session.enqueue(draft, media).await?;
        let complete = wait_until(&runtime, |s| {
            s.chat.outbox.is_empty() && s.chat.history.last_synchronized_event_id.is_some()
        })
        .await?;
        assert_eq!(complete.chat.messages.len(), 1);
        assert_eq!(complete.chat.messages[0].parts.len(), 7);
        let mut blobs = Vec::new();
        for (index, part) in complete.chat.messages[0].parts.iter().skip(1).enumerate() {
            let ChatPart::Blob { blob } = part else {
                return Err("expected uploaded blob".into());
            };
            let content = session.media(blob.blob_id.clone()).await?;
            assert_eq!(content, vec![u8::try_from(index + 1)?; 1024 * (6 - index)]);
            blobs.push(blob.blob_id.clone());
        }
        let mut offline = host();
        offline.network = NetworkState::Offline;
        runtime.update_host(offline).await?;
        assert_eq!(session.media(blobs[0].clone()).await?, vec![1; 6144]);
        assert_eq!(session.clear_media_cache().await?, 6);
        assert!(session.media(blobs[0].clone()).await.is_err());
        assert!(
            LocalStore::open(&dirs)?
                .staged_attachment(&pairing, local, LocalAttachmentId::new(1)?)?
                .is_none()
        );
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn restart_after_lost_ack_reconciles_one_cloud_event_and_retires_the_send() -> TestResult {
    with_gateway(reconcile_lost_receipt).await
}

async fn reconcile_lost_receipt(
    client: sdk::OMachineClient,
    id: o_machine_roamie_core::contract::machine::SessionId,
) -> TestResult {
    let root = tempfile::tempdir()?;
    let dirs = layout(root.path())?;
    let vault = Arc::new(DeviceVault::default());
    let mut store = LocalStore::open(&dirs)?;
    let pairing = register(&mut store, &id)?;
    let bytes = SecretBytes::new(b"roamie-loopback-fixture".to_vec())?;
    store.set_credential(
        &pairing,
        CredentialKind::BearerToken,
        Some(&bytes),
        vault.as_ref(),
    )?;
    let mut pending = store.restore_session(&pairing, &id, online(), 4)?;
    let local = LocalMessageId::new(u128::MAX)?;
    store.transition(&mut pending, |chat| chat.enqueue_message(input(local), &id))?;
    let mut data = client.connect_data("mobile").await?;
    let prepared = store.transition(&mut pending, |chat| chat.prepare_delivery(local, &id))?;
    data.send_frame(&prepared.frame).await?;
    assert!(matches!(
        data.recv().await,
        Some(Ok(DataServerFrame::Ack { .. }))
    ));
    data.close().await;
    drop(data);
    drop(store);
    let runtime = open(&dirs, vault, host()).await?;
    assert!(matches!(
        runtime.activate(&pairing).await,
        Err(RuntimeError::InvalidEndpoint)
    ));
    runtime.set_endpoints(&pairing, client.endpoints()).await?;
    runtime.activate(&pairing).await?;
    let replay = wait_until(&runtime, |s| s.chat.outbox.is_empty()).await?;
    assert_eq!(replay.chat.messages.len(), 1);
    assert_eq!(replay.chat.messages[0].local_message_id, Some(local));
    runtime.shutdown().await?;
    let mut check = client.connect_data("mobile").await?;
    check.sync(0, 10).await?;
    assert!(matches!(
        check.recv().await,
        Some(Ok(DataServerFrame::Sync { events, has_more: false })) if events.len() == 1
    ));
    Ok(())
}

#[tokio::test]
async fn isolated_refusal_does_not_reject_a_queued_successor() -> TestResult {
    with_gateway(|client, id| async move {
        let root = tempfile::tempdir()?;
        let dirs = layout(root.path())?;
        let runtime = open(&dirs, Arc::default(), host()).await?;
        let pairing = enroll(
            &runtime,
            &operator(&client, &id)?,
            CreatePairingRequest::data_only(None),
        )
        .await?;
        let session = runtime.activate(&pairing).await?;
        let first = LocalMessageId::new(1)?;
        let mut bad = input(first);
        bad.reply_to = Some(MessageReference {
            channel: pairing.channel().clone(),
            event_id: ChannelEventId::new(999)?,
        });
        session.enqueue(bad, vec![]).await?;
        session
            .enqueue(input(LocalMessageId::new(2)?), vec![])
            .await?;
        let result = wait_until(&runtime, |s| {
            s.chat.outbox.len() == 1 && s.chat.history.last_synchronized_event_id.is_some()
        })
        .await?;
        assert_eq!(
            result.chat.outbox[0].delivery,
            MessageDeliveryState::Rejected
        );
        assert_eq!(
            result.chat.messages[0].local_message_id,
            Some(LocalMessageId::new(2)?)
        );
        session.discard_unsent(first).await?;
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}
