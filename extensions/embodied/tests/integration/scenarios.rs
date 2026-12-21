// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Loopback integration scenarios grouped by the boundary under test.

use serde_json::json;

use crate::harness::EmbodiedHarness;

mod action_chunks;
mod agent_surface;
mod continuation;
mod controller_failover;
mod decisions;
mod dialogue;
mod dispatch;
mod expiry;
mod grants;
mod management;
mod notifications;
mod realtime;
mod safety;
mod tool_lifecycle;
mod transport;

async fn count_bot_text_events(
    harness: &EmbodiedHarness,
    bot_id: &proto::BotId,
    needle: &str,
) -> Result<usize, Box<dyn std::error::Error + Send + Sync>> {
    let raw = harness
        .admin
        .control(
            "event.list",
            json!({ "timeline": format!("bot:{bot_id}"), "limit": 100 }),
        )
        .await?;
    let events: Vec<proto::event::Event> = serde_json::from_value(raw.payload["events"].clone())?;
    Ok(events
        .iter()
        .filter(|ev| match &ev.kind {
            proto::event::EventKind::User { parts, .. } => parts
                .iter()
                .any(|p| p.as_text().is_some_and(|t| t.contains(needle))),
            _ => false,
        })
        .count())
}
