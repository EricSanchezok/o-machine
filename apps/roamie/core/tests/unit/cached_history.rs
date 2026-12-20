// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::fixtures::{TestResult, live, online, reply, session};
use o_machine_roamie_core::{
    ChatSession, RoamieError,
    contract::{history::CachedHistoryPage, identifiers::ChannelEventId},
};

#[test]
fn preparation_includes_live_rows_without_publishing_uncommitted_progress() -> TestResult {
    let (mut chat, id) = session()?;
    let one = reply(&id, 1, None);
    chat.apply_data_frame(live(one.clone()), &id)?;
    let before = chat.snapshot();
    let page =
        chat.prepare_history_page(None, vec![one.clone(), reply(&id, 5, None)], true, &id)?;
    assert_eq!(page.channel(), &id.channel);
    assert_eq!(page.previous_cursor(), None);
    assert_eq!(page.next_cursor(), Some(ChannelEventId::new(5)?));
    assert_eq!(page.messages().len(), 2);
    drop(page);
    assert_eq!(chat.snapshot(), before);
    let page = chat.prepare_history_page(None, vec![one.clone()], false, &id)?;
    let concurrent = chat.prepare_history_page(None, vec![one], true, &id)?;
    chat.apply_committed_page(page)?;
    let current = chat.snapshot();
    assert_eq!(
        chat.apply_committed_page(concurrent),
        Err(RoamieError::InvalidHistoryPage)
    );
    assert_eq!(chat.snapshot(), current);
    let stale = chat.prepare_history_page(
        chat.history_progress().last_synchronized_event_id,
        vec![reply(&id, 6, None)],
        false,
        &id,
    )?;
    chat.reconnect(id.successor(id.channel.clone())?, online())?;
    assert_eq!(
        chat.apply_committed_page(stale),
        Err(RoamieError::StaleSession)
    );
    Ok(())
}

#[test]
fn a_late_conflict_rejects_the_whole_prepared_page() -> TestResult {
    let (mut chat, id) = session()?;
    let page = chat.prepare_history_page(
        None,
        vec![reply(&id, 1, None), reply(&id, 5, None)],
        false,
        &id,
    )?;
    chat.apply_data_frame(live(reply(&id, 5, Some(2))), &id)?;
    let before = chat.snapshot();
    assert_eq!(
        chat.apply_committed_page(page),
        Err(RoamieError::ConflictingEvent)
    );
    assert_eq!(chat.snapshot(), before);
    Ok(())
}

#[test]
fn recovery_hydrates_a_window_then_pages_backwards_without_a_network_frame() -> TestResult {
    let (mut chat, id) = session()?;
    let page = chat.prepare_history_page(
        None,
        vec![
            reply(&id, 1, None),
            reply(&id, 7, None),
            reply(&id, 12, None),
        ],
        false,
        &id,
    )?;
    let rows = page.messages().to_vec();
    chat.apply_committed_page(page)?;
    let recovery = chat.recovery_state();
    let next = id.successor(id.channel.clone())?;
    let mut fresh = ChatSession::recover(recovery.clone(), next.clone(), online())?;
    fresh.hydrate_cached_history(
        CachedHistoryPage {
            channel: id.channel.clone(),
            before: None,
            has_earlier: true,
            messages: rows[2..].to_vec(),
        },
        &next,
    )?;
    let older = CachedHistoryPage {
        channel: id.channel.clone(),
        before: fresh
            .history_progress()
            .earlier_page
            .ok_or("missing first page")?
            .before,
        has_earlier: false,
        messages: rows[..2].to_vec(),
    };
    fresh.hydrate_cached_history(older.clone(), &next)?;
    assert!(fresh.history_progress().earlier_page.is_none());
    let version = fresh.version().clone();
    fresh.hydrate_cached_history(older, &next)?;
    assert_eq!(fresh.version(), &version);
    assert!(fresh.messages().eq(rows.iter()));
    assert_eq!(fresh.recovery_state(), recovery);
    Ok(())
}

#[test]
fn foreign_uncommitted_unordered_or_overlapping_cache_pages_are_atomic_rejections() -> TestResult {
    let (mut chat, id) = session()?;
    let page = chat.prepare_history_page(
        None,
        vec![reply(&id, 3, None), reply(&id, 5, None)],
        false,
        &id,
    )?;
    let rows = page.messages().to_vec();
    chat.apply_committed_page(page)?;
    chat.trim_synchronized_history(0, &id)?;
    let before = chat.snapshot();
    let mut foreign = id.channel.clone();
    foreign.source_id = proto::SourceId::new("other")?;
    let mut future = rows.clone();
    future[1].event_id = ChannelEventId::new(6)?;
    for (channel, anchor, messages) in [
        (foreign, None, rows.clone()),
        (id.channel.clone(), Some(rows[1].event_id), rows.clone()),
        (id.channel.clone(), None, future),
        (id.channel.clone(), None, rows.into_iter().rev().collect()),
    ] {
        let page = CachedHistoryPage {
            channel,
            before: anchor,
            has_earlier: false,
            messages,
        };
        assert!(matches!(
            chat.hydrate_cached_history(page, &id),
            Err(RoamieError::ChannelMismatch | RoamieError::InvalidHistoryPage)
        ));
        assert_eq!(chat.snapshot(), before);
    }
    Ok(())
}
