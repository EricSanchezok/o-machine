// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Local delivery state must converge with real cloud receipts after a lost acknowledgment.

use o_machine_roamie_core::{
    ChatSession,
    contract::{
        chat::{MessageDraft, MessageReference, SendMessageInput},
        delivery::MessageDeliveryState,
        identifiers::{ChannelEventId, LocalMessageId},
    },
};
use proto::{StreamFrame, wire::DataServerFrame};

use super::harness::{TestResult, online, with_gateway};

#[tokio::test]
async fn lost_ack_reconnect_replay_and_retry_leave_one_cloud_event() -> TestResult {
    with_gateway(|client, first| async move {
        let online = online();
        let mut chat = ChatSession::new(first.clone(), online);
        let local_id = LocalMessageId::new(u128::MAX)?;
        let receipt = chat.enqueue_message(
            SendMessageInput {
                priority: proto::Priority::High,
                local_message_id: local_id,
                draft: MessageDraft {
                    text: "hello from mobile".into(),
                    attachments: vec![],
                },
                reply_to: None,
            },
            &first,
        )?;
        let mut original = client.connect_data("mobile").await?;
        let initial_send = chat.prepare_delivery(receipt.local_message_id, &first)?;
        original.send_frame(&initial_send.frame).await?;
        // Use the gateway receipt as proof of persistence, but discard it on the client side.
        let lost_ack = original.recv().await.ok_or("missing original receipt")??;
        let DataServerFrame::Ack { event_id, .. } = lost_ack else {
            return Err("expected Ack before echo".into());
        };
        original.close().await;
        drop(original);

        let second = first.successor(first.channel.clone())?;
        let mut reconnected = client.connect_data("mobile").await?;
        chat.reconnect(second.clone(), online)?;
        reconnected.sync(0, 10).await?;
        let page = reconnected.recv().await.ok_or("missing recovery page")??;
        assert!(
            matches!(&page, DataServerFrame::Sync {events, has_more: false} if events.len() == 1)
        );
        chat.apply_data_frame(page, &second)?;
        assert_eq!(chat.snapshot().chat.visible_pending_messages().count(), 0);

        let retry = chat.prepare_delivery(local_id, &second)?;
        reconnected.send_frame(&retry.frame).await?;
        let retry_ack = reconnected.recv().await.ok_or("missing retry receipt")??;
        assert_eq!(retry_ack, lost_ack);
        chat.apply_data_frame(retry_ack, &second)?;
        reconnected.sync(0, 10).await?;
        let DataServerFrame::Sync { events, has_more } = reconnected
            .recv()
            .await
            .ok_or("missing verification page")??
        else {
            return Err("unexpected duplicate live echo".into());
        };
        assert!(!has_more);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].id, event_id);
        let committed = chat.prepare_history_page(None, events, has_more, &second)?;
        chat.apply_committed_page(committed)?;
        let snapshot = chat.snapshot().chat;
        assert!(snapshot.outbox.is_empty());
        assert_eq!(snapshot.messages.len(), 1);
        assert_eq!(snapshot.messages[0].local_message_id, Some(local_id));
        assert_eq!(
            snapshot.history.last_synchronized_event_id,
            Some(ChannelEventId::new(event_id)?)
        );
        reconnected.close().await;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn invalid_reply_target_does_not_leave_a_send_in_flight() -> TestResult {
    with_gateway(|client, id| async move {
        let mut chat = ChatSession::new(id.clone(), online());
        let mut connection = client.connect_data("mobile").await?;
        let local_id = LocalMessageId::new(4)?;
        chat.enqueue_message(
            SendMessageInput {
                priority: proto::Priority::High,
                local_message_id: local_id,
                draft: MessageDraft {
                    text: "reply".to_owned(),
                    attachments: vec![],
                },
                reply_to: Some(MessageReference {
                    channel: id.channel.clone(),
                    event_id: ChannelEventId::new(9999)?,
                }),
            },
            &id,
        )?;
        let prepared = chat.prepare_delivery(local_id, &id)?;
        connection.send_frame(&prepared.frame).await?;
        let frame = connection.recv().await.ok_or("no frame")??;
        assert!(matches!(&frame,DataServerFrame::Stream{
                turn_id: 0,
                frame: StreamFrame::Error { code, retryable: false, .. }
            } if code == "invalid_argument"));
        chat.apply_data_frame(frame, &id)?;
        assert_eq!(
            chat.snapshot().chat.outbox[0].delivery,
            MessageDeliveryState::Rejected
        );
        connection.close().await;
        Ok(())
    })
    .await
}
