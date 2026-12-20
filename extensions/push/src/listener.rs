// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Reduce the signal before retaining anything. Never forward message parts,
//! model calls, reasoning, tool results, names, operator labels or error text.

use crate::contract::Destination;
use proto::{
    SourceId,
    actor::Actor,
    event::{EventKind, EventStream, Part},
    signal::Signal,
    store::BotStatus,
};

pub struct Activity {
    pub key: String,
    pub channel: Option<SourceId>,
    pub destination: Destination,
    pub occurred_at_ms: i64,
}

impl Activity {
    pub fn from_signal(signal: &Signal, now_ms: i64) -> Option<Self> {
        match signal {
            Signal::EventAppended {
                event,
                standalone: false,
            } if !event.interrupted => {
                let (EventStream::Channel(channel), EventKind::Assistant(reply)) =
                    (&event.stream, &event.kind)
                else {
                    return None;
                };
                let visible = reply.parts.iter().any(|part| match part {
                    Part::Text { text } => !text.trim().is_empty(),
                    Part::Blob { .. } | Part::Data { .. } => true,
                });
                if !visible || !reply.calls.is_empty() || event.id == 0 {
                    return None;
                }
                Some(Self {
                    key: format!("reply/{}", event.id),
                    channel: Some(channel.clone()),
                    destination: Destination::Reply { event_id: event.id },
                    occurred_at_ms: event.created_at,
                })
            }
            // A completed turn only means there may be new activity in this Bot.
            Signal::TurnFinished {
                actor: Actor::Bot { id, .. },
                aborted: false,
                final_event_id: Some(event_id),
                ..
            } if *event_id > 0 => Some(Self {
                key: format!("bot/{id}/{event_id}"),
                channel: None,
                destination: Destination::Bot { bot_id: id.clone() },
                occurred_at_ms: now_ms,
            }),
            // A status fact has no event ID. Coalesce repeated terminal reports in
            // one minute, including any preceding turn notification for this Bot.
            Signal::BotStatusChanged {
                bot_id,
                status: BotStatus::Failed | BotStatus::Cancelled,
                ..
            } => Some(Self {
                key: format!("status/{bot_id}/{}", now_ms.div_euclid(60_000)),
                channel: None,
                destination: Destination::Bot {
                    bot_id: bot_id.clone(),
                },
                occurred_at_ms: now_ms,
            }),
            _ => None,
        }
    }
}
