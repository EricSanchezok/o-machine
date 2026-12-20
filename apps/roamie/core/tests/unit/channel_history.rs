// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_roamie_core::{
    RoamieError,
    contract::{
        connection::SynchronizationState,
        history::CachedHistoryPage,
        identifiers::{ChannelEventId, LocalMessageId},
        voice::VoiceEffect,
    },
};
use proto::{
    BotId, SourceId,
    event::{EventKind, EventStream, Part},
};

use super::fixtures::{TestResult, ack, echo, live, replay, reply, send, session};

#[test]
fn ack_and_live_high_water_do_not_skip_uncommitted_pages() -> TestResult {
    let (mut chat, id) = session()?;
    let first = ChannelEventId::new(100)?;
    super::fixtures::commit_page(&mut chat, None, vec![reply(&id, 100, None)], true, &id)?;
    let local_id = LocalMessageId::new(1)?;
    chat.enqueue_message(send(local_id, "hi"), &id)?;
    chat.prepare_delivery(local_id, &id)?;
    chat.apply_data_frame(ack(local_id, 105), &id)?;
    chat.apply_data_frame(live(reply(&id, 107, Some(105))), &id)?;
    chat.apply_data_frame(replay(vec![reply(&id, 50, None)]), &id)?;
    let progress = chat.snapshot().chat.history;
    assert_eq!(progress.last_seen_event_id, Some(ChannelEventId::new(107)?));
    assert_eq!(
        progress.oldest_loaded_event_id,
        Some(ChannelEventId::new(50)?)
    );
    assert_eq!(progress.last_synchronized_event_id, Some(first));
    assert_eq!(progress.synchronization, SynchronizationState::CatchingUp);
    super::fixtures::commit_page(
        &mut chat,
        Some(first),
        vec![
            reply(&id, 103, None),
            echo(&id, 105, local_id),
            reply(&id, 107, Some(105)),
        ],
        false,
        &id,
    )?;
    let result = chat.snapshot().chat;
    assert_eq!(
        result.history.last_synchronized_event_id,
        progress.last_seen_event_id
    );
    assert_eq!(
        result.history.synchronization,
        SynchronizationState::Current
    );
    assert_eq!(
        result
            .messages
            .iter()
            .map(|m| m.event_id.get())
            .collect::<Vec<_>>(),
        [50, 100, 103, 105, 107]
    );
    assert!(result.outbox.is_empty());
    assert_eq!(
        super::fixtures::commit_page(&mut chat, Some(first), vec![], false, &id),
        Err(RoamieError::InvalidHistoryPage)
    );
    Ok(())
}

#[test]
fn foreign_timeline_anywhere_rejects_the_complete_page() -> TestResult {
    let (mut chat, id) = session()?;
    let before = chat.snapshot();
    for stream in [
        EventStream::Channel(SourceId::new("desktop:other")?),
        EventStream::Foreground,
        EventStream::Bot(BotId::new("bot:1")?),
    ] {
        let mut foreign = reply(&id, 2, None);
        foreign.stream = stream;
        assert_eq!(
            super::fixtures::commit_page(
                &mut chat,
                None,
                vec![reply(&id, 1, None), foreign],
                false,
                &id
            ),
            Err(RoamieError::ChannelMismatch)
        );
        assert_eq!(chat.snapshot(), before);
    }
    Ok(())
}

#[test]
fn malformed_pages_and_rewritten_events_never_partially_apply() -> TestResult {
    let (mut chat, id) = session()?;
    let local_id = LocalMessageId::new(9)?;
    let before = chat.snapshot();
    for events in [
        vec![],
        vec![reply(&id, 5, None), reply(&id, 4, None)],
        vec![echo(&id, 2, local_id), echo(&id, 4, local_id)],
    ] {
        assert_eq!(
            super::fixtures::commit_page(&mut chat, None, events, true, &id),
            Err(RoamieError::InvalidHistoryPage)
        );
        assert_eq!(chat.snapshot(), before);
    }
    chat.apply_data_frame(live(reply(&id, 5, None)), &id)?;
    let before_conflict = chat.snapshot();
    let mut rewritten = reply(&id, 5, None);
    rewritten.kind = EventKind::User {
        parts: vec![Part::text("rewrite")],
    };
    assert_eq!(
        chat.apply_data_frame(replay(vec![reply(&id, 1, None), rewritten]), &id),
        Err(RoamieError::ConflictingEvent)
    );
    assert_eq!(chat.snapshot(), before_conflict);
    Ok(())
}

#[test]
fn same_channel_missing_optional_key_reconciles_by_acknowledged_id() -> TestResult {
    let (mut chat, id) = session()?;
    let local = LocalMessageId::new(2)?;
    chat.enqueue_message(send(local, "text"), &id)?;
    chat.prepare_delivery(local, &id)?;
    chat.apply_data_frame(ack(local, 4), &id)?;
    let mut event = echo(&id, 4, local);
    event.idempotency_key = None;
    chat.apply_data_frame(live(event.clone()), &id)?;
    chat.apply_data_frame(replay(vec![event]), &id)?;
    let view = chat.snapshot().chat;
    assert!(view.outbox.is_empty());
    assert_eq!(view.messages[0].local_message_id, Some(local));
    Ok(())
}

#[test]
fn memory_pressure_keeps_pending_playing_and_uncommitted_rows() -> TestResult {
    let (mut chat, id) = session()?;
    let local = LocalMessageId::new(42)?;
    chat.enqueue_message(send(local, "pending"), &id)?;
    chat.prepare_delivery(local, &id)?;
    super::fixtures::commit_page(
        &mut chat,
        None,
        vec![
            reply(&id, 1, None),
            echo(&id, 2, local),
            reply(&id, 3, None),
            reply(&id, 4, None),
        ],
        false,
        &id,
    )?;
    chat.apply_data_frame(live(reply(&id, 6, None)), &id)?;
    let VoiceEffect::PlayReply { operation_id, .. } =
        chat.read_reply_aloud(ChannelEventId::new(3)?, &id)?
    else {
        return Err("manual playback did not start".into());
    };
    assert_eq!(chat.trim_synchronized_history(2, &id)?, 1);
    assert_eq!(chat.trim_synchronized_history(0, &id)?, 1);
    let snapshot = chat.snapshot().chat;
    assert_eq!(
        snapshot
            .messages
            .iter()
            .map(|row| row.event_id.get())
            .collect::<Vec<_>>(),
        [2, 3, 6]
    );
    assert_eq!(snapshot.visible_pending_messages().count(), 0);
    assert_eq!(
        snapshot.history.oldest_loaded_event_id,
        Some(ChannelEventId::new(2)?)
    );
    let version = chat.version().clone();
    assert_eq!(chat.trim_synchronized_history(0, &id)?, 0);
    assert_eq!(chat.change_since(&version), None);

    chat.apply_data_frame(ack(local, 2), &id)?;
    assert_eq!(chat.trim_synchronized_history(0, &id)?, 1);
    assert_eq!(
        chat.history_progress()
            .earlier_page
            .ok_or("lost the gap")?
            .before,
        Some(ChannelEventId::new(6)?)
    );
    chat.on_playback_finished(operation_id, &id)?;
    assert_eq!(chat.trim_synchronized_history(0, &id)?, 1);
    let progress = chat.snapshot().chat.history;
    assert_eq!(
        progress.oldest_loaded_event_id,
        Some(ChannelEventId::new(6)?)
    );
    assert_eq!(
        progress.last_synchronized_event_id,
        Some(ChannelEventId::new(4)?)
    );
    assert_eq!(progress.last_seen_event_id, Some(ChannelEventId::new(6)?));
    super::fixtures::commit_page(
        &mut chat,
        progress.last_synchronized_event_id,
        vec![reply(&id, 6, None)],
        false,
        &id,
    )?;
    assert_eq!(chat.trim_synchronized_history(0, &id)?, 1);
    assert_eq!(chat.snapshot().chat.history.oldest_loaded_event_id, None);
    assert_eq!(
        chat.history_progress()
            .earlier_page
            .ok_or("lost the latest page")?
            .before,
        None
    );
    assert_eq!(
        chat.recovery_state().last_synchronized_event_id,
        Some(ChannelEventId::new(6)?)
    );
    Ok(())
}

#[test]
fn retained_playback_is_not_a_paging_boundary() -> TestResult {
    let (mut chat, id) = session()?;
    let rows = [1, 4, 7, 25, 31].map(|event| reply(&id, event, None));
    super::fixtures::commit_page(&mut chat, None, rows.to_vec(), false, &id)?;
    let original = chat.snapshot().chat.messages;
    chat.read_reply_aloud(ChannelEventId::new(1)?, &id)?;
    assert_eq!(chat.trim_synchronized_history(2, &id)?, 2);
    let progress = chat.history_progress();
    assert_eq!(
        progress.oldest_loaded_event_id,
        Some(ChannelEventId::new(1)?)
    );
    let before = progress
        .earlier_page
        .ok_or("expected an older page")?
        .before;
    assert_eq!(before, Some(ChannelEventId::new(25)?));
    // A cached range requested before eviction cannot cover the new gap.
    chat.hydrate_cached_history(
        CachedHistoryPage {
            channel: id.channel.clone(),
            before: progress.oldest_loaded_event_id,
            has_earlier: false,
            messages: Vec::new(),
        },
        &id,
    )?;
    assert_eq!(chat.history_progress(), progress);
    chat.hydrate_cached_history(
        CachedHistoryPage {
            channel: id.channel.clone(),
            before,
            has_earlier: true,
            messages: original[1..3].to_vec(),
        },
        &id,
    )?;
    let next = chat
        .history_progress()
        .earlier_page
        .ok_or("missing last page")?;
    assert_eq!(next.before, Some(ChannelEventId::new(4)?));
    // A page containing only the protected reply must still retire its button.
    let previous = chat.version().clone();
    chat.hydrate_cached_history(
        CachedHistoryPage {
            channel: id.channel.clone(),
            before: next.before,
            has_earlier: false,
            messages: original[..1].to_vec(),
        },
        &id,
    )?;
    assert!(chat.change_since(&previous).is_some());
    assert_eq!(chat.snapshot().chat.messages, original);
    assert!(chat.history_progress().earlier_page.is_none());
    assert_eq!(
        chat.history_progress().last_synchronized_event_id,
        progress.last_synchronized_event_id
    );
    Ok(())
}
