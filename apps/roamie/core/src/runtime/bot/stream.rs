// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Subscribe before the history RPC. A single reader orders hydration, lag
//! recovery and subsequent frames. No asynchronous page can overwrite a newer tail.

use super::{BotThreadSnapshot, RuntimeError, receive};
use crate::{
    BotTimeline,
    contract::{
        bot::{BotActivity, BotChange},
        connection::ConnectionState,
        machine::SessionId,
    },
    runtime::RuntimeResult,
};
use proto::{BotId, SignalFilter, SignalTopic, signal::Signal, wire::SignalServerFrame};
use sdk::{OMachineClient, ReconnectPolicy};
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::watch,
    time::{Instant, sleep},
};

const DELTA_WINDOW: Duration = Duration::from_millis(33);

pub(super) struct Subscription {
    pub owner: SessionId,
    pub bot_id: BotId,
    pub client: Arc<OMachineClient>,
    pub history_window: usize,
    pub reconnect: ReconnectPolicy,
    pub updates: watch::Sender<BotThreadSnapshot>,
}

impl Subscription {
    pub(super) async fn run(self) -> RuntimeError {
        let mut attempts = 0;
        loop {
            let Err(error) = self.read_connection(&mut attempts).await else {
                return RuntimeError::Interrupted;
            };
            let retry = error.retry_delay(&self.reconnect, attempts);
            self.updates.send_modify(|view| {
                view.connection = if retry.is_some() {
                    ConnectionState::Reconnecting
                } else {
                    ConnectionState::Disconnected
                };
                view.error = Some(error);
                if error.transient() {
                    if let Some(timeline) = &mut view.timeline {
                        timeline.clear_preview();
                    }
                } else {
                    view.timeline = None;
                    view.activity = None;
                }
            });
            let Some(delay) = retry else { return error };
            attempts = attempts.saturating_add(1);
            sleep(delay).await;
        }
    }

    async fn read_connection(&self, attempts: &mut u32) -> RuntimeResult<()> {
        let filter = SignalFilter::topics([
            SignalTopic::Events,
            SignalTopic::Turns,
            SignalTopic::Bots,
            SignalTopic::Stream,
        ])
        .with_bot_ids([self.bot_id.clone()]);
        let mut socket = self.client.connect_signals(filter.clone()).await?;
        if socket.initial_filter() != &filter {
            return Err(RuntimeError::Protocol);
        }
        let (mut activity, mut timeline) = self.load().await?;
        *attempts = 0;
        self.publish(&activity, &timeline);
        let flush = sleep(DELTA_WINDOW);
        tokio::pin!(flush);
        let mut pending = false;
        loop {
            let frame = tokio::select! {
                biased;
                () = &mut flush, if pending => {
                    pending = false;
                    self.publish(&activity, &timeline);
                    continue;
                }
                frame = receive(&mut socket) => frame?,
            };
            let change = match frame {
                SignalServerFrame::Signal { signal } if filter.matches(&signal) => {
                    Self::apply(&mut activity, &mut timeline, signal)?
                }
                SignalServerFrame::Lagged { .. } => BotChange::RefreshHistory,
                SignalServerFrame::Subscribed { filter: confirmed } if confirmed != filter => {
                    return Err(RuntimeError::Protocol);
                }
                _ => continue,
            };
            match change {
                BotChange::Unchanged => continue,
                BotChange::Delta => {
                    // A continuous burst cannot push the first token's deadline back.
                    if !pending {
                        flush.as_mut().reset(Instant::now() + DELTA_WINDOW);
                        pending = true;
                    }
                    continue;
                }
                BotChange::RefreshHistory => {
                    timeline.clear_preview();
                    self.updates.send_modify(|view| {
                        view.connection = ConnectionState::Reconnecting;
                        view.timeline = Some(timeline.clone());
                    });
                    let (latest, history) = self.load().await?;
                    activity = latest;
                    timeline.refresh_history(history);
                }
                BotChange::Milestone => {}
            }
            pending = false;
            self.publish(&activity, &timeline);
        }
    }

    fn apply(
        activity: &mut BotActivity,
        timeline: &mut BotTimeline,
        signal: Signal,
    ) -> RuntimeResult<BotChange> {
        match signal {
            Signal::BotUpdated { bot } => *activity = BotActivity::from(bot.as_ref()),
            Signal::BotStatusChanged {
                status,
                status_note,
                name,
                ..
            } => {
                activity.name = name;
                activity.status = status;
                activity.status_note = status_note;
                if !status.is_running() {
                    timeline.finish_active_turn();
                }
            }
            other => return Ok(timeline.observe(other)?),
        }
        Ok(BotChange::Milestone)
    }

    async fn load(&self) -> RuntimeResult<(BotActivity, BotTimeline)> {
        let record = self
            .client
            .bots()
            .get(&self.bot_id)
            .await
            .map_err(RuntimeError::control_read_failure)?
            .ok_or(RuntimeError::Refused)?;
        let activity = super::commands::checked_activity(&self.bot_id, &record)?;
        let page = self
            .client
            .timeline()
            .events_before(
                &format!("bot:{}", self.bot_id),
                None,
                Some(self.history_window),
            )
            .await
            .map_err(RuntimeError::control_read_failure)?;
        let timeline = BotTimeline::from_history(
            self.owner.clone(),
            self.bot_id.clone(),
            page,
            self.history_window,
        )?;
        Ok((activity, timeline))
    }

    fn publish(&self, activity: &BotActivity, timeline: &BotTimeline) {
        self.updates.send_replace(BotThreadSnapshot {
            connection: ConnectionState::Connected,
            error: None,
            activity: Some(activity.clone()),
            timeline: Some(timeline.clone()),
        });
    }
}
