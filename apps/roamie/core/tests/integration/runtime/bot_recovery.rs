// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Hold HTTP requests and overflow the real Signal ring to exercise the cut between
//! subscribing, loading committed history and applying subsequent stream frames.

use super::{
    bots::{ready, until},
    faults::{Connected, Reply, with_responses},
};
use crate::harness::TestResult;
use axum::http::StatusCode;
use gateway::protocol::{PATH_CONTROL, PATH_SIGNAL};
use kernel::{signal::DEFAULT_STREAM_SIGNAL_CAPACITY, store::NewEvent};
use o_machine_roamie_core::{
    BotTimeline, RoamieError,
    contract::{bot::BotRow, connection::ConnectionState},
    runtime::{BotThreadSnapshot, RuntimeError},
};
use proto::{
    BotId, Signal, StreamFrame,
    actor::Actor,
    event::{Event, EventKind, Part},
};

async fn persist(connected: &Connected, bot: &BotId, text: &str) -> TestResult<Event> {
    Ok(connected
        .events
        .append(NewEvent::bot(
            bot.clone(),
            None,
            EventKind::User {
                parts: vec![Part::text(text)],
            },
            false,
        ))
        .await?
        .into_event())
}

fn stream(bot: &BotId, turn_id: u64, frame: StreamFrame) -> Signal {
    Signal::Stream {
        actor: Actor::Bot {
            id: bot.clone(),
            name: "task".into(),
            role: None,
            hop: 0,
        },
        turn_id,
        frame,
    }
}

fn has_rows(view: &BotThreadSnapshot, count: usize) -> bool {
    view.connection == ConnectionState::Connected
        && view
            .timeline
            .as_ref()
            .is_some_and(|timeline| timeline.rows().len() == count)
}

#[tokio::test]
async fn overlap_is_deduplicated_and_dropping_focus_unsubscribes() -> TestResult {
    with_responses(async |connected| {
        let bot = connected.spawn_bot().await?;
        let baseline = connected.signals().stream_subscriber_count();
        connected.next_reply(PATH_CONTROL, Reply::Forward)?;
        let held = connected.hold_reply(PATH_CONTROL, Reply::Forward)?;
        let mut thread = connected.session.open_bot(bot.clone()).await?;
        held.arrived.await?;
        assert_eq!(connected.signals().stream_subscriber_count(), baseline + 1);
        let event = persist(&connected, &bot, "while reading").await?;
        connected.signals().publish(Signal::EventAppended {
            event,
            standalone: false,
        });
        let other = BotId::new("bot_elsewhere")?;
        for (id, text) in [(&other, "foreign"), (&bot, "one"), (&bot, " two")] {
            connected
                .signals()
                .publish(stream(id, 1, StreamFrame::Text { text: text.into() }));
        }
        held.release
            .send(())
            .map_err(|()| "history request cancelled")?;
        let found = until(&mut thread, |s| {
            s.timeline
                .as_ref()
                .and_then(BotTimeline::preview)
                .is_some_and(|p| p.text == "one two")
        })
        .await?;
        assert!(has_rows(&found, 1));
        drop(thread);
        while connected.signals().stream_subscriber_count() > baseline {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let reload = connected.hold_reply(PATH_SIGNAL, Reply::Forward)?;
        let mut again = connected.session.open_bot(bot).await?;
        reload.arrived.await?;
        let cached = again.snapshot().await?;
        assert_eq!(cached.connection, ConnectionState::Connecting);
        let history = cached.timeline.ok_or("missing local projection")?;
        assert_eq!(history.rows().len(), 1);
        assert!(history.preview().is_none());
        reload.release.send(()).map_err(|()| "socket cancelled")?;
        ready(&mut again).await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn ring_overflow_and_a_missing_end_anchor_restore_committed_events() -> TestResult {
    with_responses(async |connected| {
        let bot = connected.spawn_bot().await?;
        let mut thread = connected.session.open_bot(bot.clone()).await?;
        ready(&mut thread).await?;
        persist(&connected, &bot, "lost fact").await?;
        // No yield on this single-thread executor. The ring must overflow even though
        // each Foreground frame will be filtered out at the gateway.
        for _ in 0..=DEFAULT_STREAM_SIGNAL_CAPACITY {
            connected.signals().publish(Signal::Stream {
                actor: Actor::Foreground,
                turn_id: 2,
                frame: StreamFrame::Text {
                    text: "other actor".into(),
                },
            });
        }
        until(&mut thread, |s| has_rows(s, 1)).await?;
        let final_event = persist(&connected, &bot, "end anchor").await?;
        connected.signals().publish(stream(
            &bot,
            3,
            StreamFrame::End {
                event_id: Some(final_event.id),
            },
        ));
        let view = until(&mut thread, |s| has_rows(s, 2)).await?;
        let timeline = view.timeline.ok_or("missing recovered events")?;
        assert!(matches!(
            timeline.rows().last(),
            Some(BotRow::Message { event_id, .. }) if event_id.get() == final_event.id
        ));
        // The refresh uses the same socket. A delayed delta for the closed turn
        // must remain invisible even after obtaining a replacement history window.
        connected.signals().publish(stream(
            &bot,
            3,
            StreamFrame::Text {
                text: "late".into(),
            },
        ));
        let silence = std::time::Duration::from_millis(150);
        assert!(
            tokio::time::timeout(silence, thread.changed())
                .await
                .is_err()
        );
        assert!(connected.session.snapshot().await?.chat.messages.is_empty());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_superseded_history_load_cannot_disconnect_the_next_thread() -> TestResult {
    with_responses(async |connected| {
        let bot = connected.spawn_bot().await?;
        let held = connected.hold_reply(PATH_CONTROL, Reply::Reject(StatusCode::UNAUTHORIZED))?;
        let mut old = connected.session.open_bot(bot.clone()).await?;
        held.arrived.await?;
        let mut next = connected.session.open_bot(bot).await?;
        let _ = held.release.send(());
        ready(&mut next).await?;
        assert_eq!(
            old.changed().await.err(),
            Some(RoamieError::StaleOperation.into())
        );
        assert_eq!(connected.runtime.status().last_error, None);
        let _ = connected.session.model_choices().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn subscription_retries_a_transient_failure_but_permission_errors_stop_only_the_view()
-> TestResult {
    with_responses(async |connected| {
        let bot = connected.spawn_bot().await?;
        persist(&connected, &bot, "authoritative").await?;
        connected.next_reply(PATH_CONTROL, Reply::Reject(StatusCode::SERVICE_UNAVAILABLE))?;
        let mut thread = connected.session.open_bot(bot.clone()).await?;
        assert!(has_rows(&ready(&mut thread).await?, 1));
        connected.next_reply(PATH_CONTROL, Reply::Reject(StatusCode::FORBIDDEN))?;
        let mut denied = connected.session.open_bot(bot).await?;
        let failed = until(&mut denied, |state| state.error.is_some()).await?;
        assert_eq!(failed.error, Some(RuntimeError::PermissionDenied));
        assert!(failed.timeline.is_none());
        assert_eq!(
            connected
                .runtime
                .status()
                .environment
                .ok_or("session missing")?
                .data,
            ConnectionState::Connected
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_focused_socket_authentication_failure_retires_both_planes() -> TestResult {
    with_responses(async |connected| {
        let bot = connected.spawn_bot().await?;
        connected.next_reply(PATH_SIGNAL, Reply::Reject(StatusCode::UNAUTHORIZED))?;
        let mut thread = connected.session.open_bot(bot).await?;
        let status = connected
            .runtime
            .subscribe()
            .wait_for(|s| s.last_error.is_some())
            .await?;
        assert_eq!(
            status.last_error,
            Some(RoamieError::AuthenticationExpired.into())
        );
        let environment = status.environment.ok_or("session missing")?;
        assert_eq!(environment.data, ConnectionState::Disconnected);
        assert_eq!(environment.signal, ConnectionState::Disconnected);
        assert!(thread.snapshot().await.is_err());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn subscription_recovers_when_the_history_response_is_unreadable() -> TestResult {
    with_responses(async |connected| {
        let bot = connected.spawn_bot().await?;
        persist(&connected, &bot, "authoritative").await?;
        connected.next_reply(PATH_CONTROL, Reply::Forward)?;
        connected.next_reply(PATH_CONTROL, Reply::CorruptBody)?;
        let mut thread = connected.session.open_bot(bot).await?;
        assert!(has_rows(&ready(&mut thread).await?, 1));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn subscription_recovery_never_replays_a_command_with_an_unknown_outcome() -> TestResult {
    with_responses(async |connected| {
        let bot = connected.spawn_bot().await?;
        let mut thread = connected.session.open_bot(bot).await?;
        ready(&mut thread).await?;
        connected.next_reply(PATH_CONTROL, Reply::Reject(StatusCode::SERVICE_UNAVAILABLE))?;
        connected.next_reply(PATH_CONTROL, Reply::Reject(StatusCode::FORBIDDEN))?;
        assert_eq!(thread.stop().await, Err(RuntimeError::Refused));
        // Only an explicit second command may consume the next response.
        assert_eq!(thread.stop().await, Err(RuntimeError::PermissionDenied));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_rejected_command_keeps_the_cause_of_session_termination() -> TestResult {
    with_responses(async |connected| {
        let bot = connected.spawn_bot().await?;
        let mut thread = connected.session.open_bot(bot).await?;
        ready(&mut thread).await?;
        connected.next_reply(PATH_CONTROL, Reply::Reject(StatusCode::UNAUTHORIZED))?;
        assert_eq!(
            thread.stop().await,
            Err(RoamieError::AuthenticationExpired.into())
        );
        assert_eq!(
            connected.runtime.status().last_error,
            Some(RoamieError::AuthenticationExpired.into())
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn sustained_tokens_are_batched_without_postponing_the_first_preview() -> TestResult {
    use std::time::{Duration, Instant};

    with_responses(async |connected| {
        let bot = connected.spawn_bot().await?;
        let mut thread = connected.session.open_bot(bot.clone()).await?;
        ready(&mut thread).await?;
        let token = stream(&bot, 1, StreamFrame::Text { text: "a".into() });
        let start = Instant::now();
        // Publish two tokens synchronously before sleeping so batching always observes >1 token
        // even if scheduling stalls across the first sleep.
        connected.signals().publish(token.clone());
        connected.signals().publish(token.clone());
        let producer = async {
            loop {
                tokio::time::sleep(Duration::from_millis(2)).await;
                connected.signals().publish(token.clone());
            }
        };
        let view = tokio::select! {
            () = producer => return Err("token source ended".into()),
            result = thread.changed() => result?,
        };
        assert!(start.elapsed() >= Duration::from_millis(20));
        let timeline = view.timeline.ok_or("missing live window")?;
        assert!(
            timeline
                .preview()
                .is_some_and(|preview| preview.text.len() > 1)
        );
        assert!(timeline.rows().is_empty());
        Ok(())
    })
    .await
}
