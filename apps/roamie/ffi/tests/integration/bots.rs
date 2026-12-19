// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{
    harness::{Loopback, TestResult},
    host::{Device, connected, enroll},
};
use gateway::{GatewayServer, ServerConfig};
use kernel::store::NewEvent;
use o_machine_roamie_ffi::{
    BotSubscription, BotTimeline, FailureCode, SessionHandle,
    types::{BotQuery, BotRow, BotStatus, ConnectionState, MessageDraft, NetworkState, Priority},
};
use proto::event::{EventKind, Part};
use std::{sync::Arc, time::Duration};

async fn ready(updates: &BotSubscription) -> TestResult<Arc<BotTimeline>> {
    let mut view = updates.latest().await?;
    loop {
        match view.connection {
            ConnectionState::Connected => {
                return view.timeline.ok_or_else(|| "missing timeline".into());
            }
            ConnectionState::Disconnected => return Err("Bot subscription failed".into()),
            _ => view = updates.changed().await?,
        }
    }
}

#[tokio::test]
async fn immutable_history_and_observers_are_scoped_to_the_original_focus() -> TestResult {
    let Loopback {
        listener,
        events,
        kernel,
        client,
        session: id,
    } = Loopback::new(None).await?;
    let gateway = GatewayServer::new(kernel, ServerConfig::default());
    let scenario = async {
        let device = Device::new()?;
        let (runtime, _) = device.open(NetworkState::Online).await?;
        let pairing = enroll(&runtime, &client, &id).await?;
        let session = connected(&runtime, pairing).await?;
        let bot = session.spawn_bot("writer".into(), "write".into()).await?;
        let other = session.spawn_bot("editor".into(), "edit".into()).await?;
        check_directory_pages(&session).await?;
        for text in ["one", "two", "three"] {
            events
                .append(NewEvent::bot(
                    proto::BotId::new(&bot.bot_id)?,
                    None,
                    EventKind::User {
                        parts: vec![Part::text(text)],
                    },
                    false,
                ))
                .await?;
        }
        let thread = session.open_bot(bot.bot_id.clone()).await?;
        let updates = thread.subscribe();
        let snapshot = ready(&updates).await?;
        let independent = thread.subscribe();
        ready(&independent).await?;
        let old = thread.load_older(snapshot.clone(), 10).await?;
        assert_eq!(snapshot.clone().rows().await?.len(), 2);
        assert_eq!(old.clone().rows().await?.len(), 3);
        assert!(old.next_before().is_none());
        assert!(matches!(
            old.rows().await?.first(),
            Some(BotRow::Message { .. })
        ));
        let instruction = thread.prepare_instruction(
            MessageDraft {
                text: "write".into(),
                ..MessageDraft::default()
            },
            Priority::Urgent,
        )?;
        let renamed = thread.rename("writer2".into()).await?;
        assert_eq!(renamed.name, "writer2");
        updates.cancel();
        let current = session.open_bot(other.bot_id).await?;
        assert_eq!(
            independent
                .changed()
                .await
                .err()
                .ok_or("old observer")?
                .failure()
                .code,
            FailureCode::StaleOperation
        );
        assert_eq!(
            current
                .send_instruction(instruction)
                .await
                .err()
                .ok_or("misdirected")?
                .failure()
                .code,
            FailureCode::StaleOperation
        );
        assert!(!current.stop().await?);
        assert_eq!(current.close_permanently().await?.status, BotStatus::Closed);
        let reopened = session.open_bot(bot.bot_id).await?;
        assert_eq!(
            reopened
                .load_older(snapshot, 1)
                .await
                .err()
                .ok_or("previous focus survived")?
                .failure()
                .code,
            FailureCode::StaleOperation
        );
        runtime.shutdown().await?;
        TestResult::Ok(())
    };
    tokio::select! {
        result = gateway.serve_listener(listener) => {result?; Err("gateway stopped".into())}
        result = tokio::time::timeout(Duration::from_secs(10),scenario) => result?,
    }
}

async fn check_directory_pages(session: &SessionHandle) -> TestResult {
    let page = session
        .query_bots(BotQuery {
            limit: 1,
            ..BotQuery::default()
        })
        .await?;
    let cursor = page.next_cursor.ok_or("no next page")?;
    let next = session
        .query_bots(BotQuery {
            limit: 1,
            cursor: Some(cursor),
            ..BotQuery::default()
        })
        .await?;
    assert_ne!(next.items[0].bot_id, page.items[0].bot_id);
    Ok(())
}
