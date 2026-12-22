// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One specialist timeline. Committed projections are shared across snapshots, while
//! previews and per-connection turn numbers expire whenever Signal needs recovery.

mod live;
mod rows;

use crate::{
    Result, RoamieError,
    contract::{
        bot::{BotChange, BotMessageOrigin},
        chat::ChatPart,
        identifiers::{BotEventId, TurnId},
        machine::SessionId,
    },
};
use live::LiveTurn;
use proto::{
    BotId, SourceId,
    control::EventPage,
    event::{Event, EventKind, EventStream, Part, Source},
    signal::Signal,
};
use std::{collections::VecDeque, sync::Arc};

#[derive(Clone)]
pub struct BotTimeline {
    session_id: SessionId,
    bot_id: BotId,
    events: Arc<VecDeque<Arc<BotEvent>>>,
    has_older: bool,
    window: usize,
    live: Option<LiveTurn>,
    finished_through: Option<TurnId>,
}

impl std::fmt::Debug for BotTimeline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BotTimeline")
            .field("event_count", &self.events.len())
            .field("has_older", &self.has_older)
            .finish_non_exhaustive()
    }
}

#[derive(PartialEq, Eq)]
struct BotEvent {
    id: BotEventId,
    created_at_ms: i64,
    interrupted: bool,
    content: Content,
}

#[derive(PartialEq, Eq)]
enum Content {
    Input {
        origin: BotMessageOrigin,
        parts: Vec<ChatPart>,
    },
    Assistant {
        thought: bool,
        parts: Vec<ChatPart>,
        calls: Vec<Call>,
    },
    Result {
        call_id: String,
        failed: bool,
    },
}

#[derive(Clone, PartialEq, Eq)]
struct Call {
    id: String,
    name: String,
}

impl BotTimeline {
    pub fn from_history(
        session_id: SessionId,
        bot_id: BotId,
        page: EventPage,
        window: usize,
    ) -> Result<Self> {
        let events = project_page(
            &session_id,
            &bot_id,
            None,
            page.events,
            page.has_more,
            window,
        )?;
        Ok(Self {
            session_id,
            bot_id,
            events: Arc::new(events),
            window,
            has_older: page.has_more,
            live: None,
            finished_through: None,
        })
    }

    pub const fn bot_id(&self) -> &BotId {
        &self.bot_id
    }

    pub const fn session_id(&self) -> &SessionId {
        &self.session_id
    }

    pub fn next_before(&self) -> Option<BotEventId> {
        self.events
            .front()
            .filter(|_| self.has_older)
            .map(|event| event.id)
    }

    /// Extend an explicit browsing snapshot. Never advance the live tail with a history read.
    pub fn prepend_history(
        &mut self,
        before: BotEventId,
        page: EventPage,
        limit: usize,
    ) -> Result<()> {
        if self.next_before() != Some(before) {
            return Err(RoamieError::InvalidHistoryPage);
        }
        let mut older = project_page(
            &self.session_id,
            &self.bot_id,
            Some(before),
            page.events,
            page.has_more,
            limit,
        )?;
        self.window = self.window.saturating_add(older.len());
        older.extend(self.events.iter().cloned());
        self.events = Arc::new(older);
        self.has_older = page.has_more;
        Ok(())
    }

    pub(crate) fn clear_preview(&mut self) {
        self.live = None;
    }

    /// A lag report replaces the committed window within the same Signal connection.
    /// Preserve its closed-turn boundary across this refresh, never across reconnects.
    pub(crate) fn refresh_history(&mut self, replacement: Self) {
        self.events = replacement.events;
        self.has_older = replacement.has_older;
        self.live = None;
    }

    /// A single Bot executes one turn at a time. Its event IDs are global and can have gaps.
    pub fn observe(&mut self, signal: Signal) -> Result<BotChange> {
        if signal.bot_id() != Some(self.bot_id.as_str()) {
            return Ok(BotChange::Unchanged);
        }
        match signal {
            Signal::EventAppended { event, .. } => {
                let projected = project_event(&self.session_id.channel.source_id, event)?;
                self.append(projected)
            }
            Signal::Stream { turn_id, frame, .. } => self.apply_frame(TurnId::new(turn_id)?, frame),
            Signal::TurnFinished {
                turn_id,
                final_event_id,
                ..
            } => self.finish(TurnId::new(turn_id)?, final_event_id),
            _ => Ok(BotChange::Unchanged),
        }
    }

    fn append(&mut self, event: BotEvent) -> Result<BotChange> {
        if self.events.back().is_some_and(|tail| event.id <= tail.id) {
            // The initial page can already include events waiting in the subscribed socket.
            if let Ok(index) = self.events.binary_search_by_key(&event.id, |row| row.id) {
                if *self.events[index] != event {
                    return Err(RoamieError::InvalidHistoryPage);
                }
            } else if self.events.front().is_some_and(|head| event.id > head.id) {
                return Ok(BotChange::RefreshHistory);
            }
            return Ok(BotChange::Unchanged);
        }
        if let Some(live) = &mut self.live {
            live.reconcile(&event.content);
        }
        let events = Arc::make_mut(&mut self.events);
        events.push_back(Arc::new(event));
        if events.len() > self.window {
            events.pop_front();
            self.has_older = true;
        }
        Ok(BotChange::Milestone)
    }
}

fn project_page(
    session: &SessionId,
    bot: &BotId,
    before: Option<BotEventId>,
    events: Vec<Event>,
    has_more: bool,
    limit: usize,
) -> Result<VecDeque<Arc<BotEvent>>> {
    if !(1..=1000).contains(&limit) || events.len() > limit || (has_more && events.is_empty()) {
        return Err(RoamieError::InvalidHistoryPage);
    }
    let mut previous = None;
    events
        .into_iter()
        .map(|event| {
            if !matches!(&event.stream, EventStream::Bot(id) if id == bot) {
                return Err(RoamieError::InvalidHistoryPage);
            }
            let projected = project_event(&session.channel.source_id, event)?;
            if Some(projected.id) <= previous || before.is_some_and(|end| projected.id >= end) {
                return Err(RoamieError::InvalidHistoryPage);
            }
            previous = Some(projected.id);
            Ok(Arc::new(projected))
        })
        .collect()
}

fn project_event(local: &SourceId, event: Event) -> Result<BotEvent> {
    let content = match event.kind {
        EventKind::User { mut parts } => {
            let source = event.source.as_ref();
            let origin = match source {
                Some(sender) if &sender.id == local => BotMessageOrigin::ThisDevice,
                Some(sender) if sender.kind == "foreground" => BotMessageOrigin::Foreground,
                Some(sender) if sender.kind == "bot" => BotMessageOrigin::OtherBot,
                Some(sender) if sender.id.extension_id().is_some() => BotMessageOrigin::Extension,
                _ => BotMessageOrigin::OtherSource,
            };
            if let Some(source) = source {
                remove_attribution(&mut parts, source);
            }
            Content::Input {
                origin,
                parts: parts.into_iter().map(ChatPart::from).collect(),
            }
        }
        EventKind::Assistant(turn) => Content::Assistant {
            thought: !turn.reasoning.is_empty(),
            parts: turn.parts.into_iter().map(ChatPart::from).collect(),
            calls: turn
                .calls
                .into_iter()
                .map(|call| Call {
                    id: call.call_id,
                    name: call.name,
                })
                .collect(),
        },
        EventKind::CapabilityResult {
            call_id, is_error, ..
        } => Content::Result {
            call_id,
            failed: is_error,
        },
    };
    Ok(BotEvent {
        id: BotEventId::new(event.id)?,
        created_at_ms: event.created_at,
        interrupted: event.interrupted,
        content,
    })
}

/// Strip only a kernel routing header matching the authenticated source. Preserve a
/// user's own leading whitespace or bracketed text on the next line.
fn remove_attribution(parts: &mut Vec<Part>, source: &Source) {
    let Some(Part::Text { text }) = parts.first_mut() else {
        return;
    };
    let header = match source.kind.as_str() {
        "foreground" => "[from: foreground]".to_owned(),
        "bot" => {
            let Some(name) = source.meta.get("bot_name").and_then(proto::Value::as_str) else {
                return;
            };
            format!("[from: {} ({name})]", source.id)
        }
        _ => match source
            .meta
            .get("label")
            .and_then(proto::Value::as_str)
            .map(str::trim)
            .filter(|label| !label.is_empty())
        {
            Some(label) => format!("[source: {} ({}, \"{label}\")]", source.id, source.kind),
            None => format!("[source: {} ({})]", source.id, source.kind),
        },
    };
    if text == &header {
        parts.remove(0);
    } else if text
        .strip_prefix(&header)
        .is_some_and(|rest| rest.starts_with('\n'))
    {
        text.drain(..=header.len());
    }
}
