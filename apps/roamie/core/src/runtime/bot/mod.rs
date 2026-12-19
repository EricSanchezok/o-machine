// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Only Bot changes are subscribed. Refresh the complete projection on subscribe,
//! a matching fact or a lag report. Never put a raw Signal in a host notification.

use super::{RuntimeError, RuntimeResult, SessionHandle, transport::Observation};
use crate::contract::{bot::BotActivity, connection::ConnectionState};
use proto::{SignalFilter, SignalTopic, wire::SignalServerFrame};
use sdk::{OMachineClient, ReconnectPolicy};
use std::sync::Arc;
use tokio::sync::mpsc;

pub(super) async fn watch_activity(
    client: Arc<OMachineClient>,
    events: mpsc::Sender<Observation>,
    policy: ReconnectPolicy,
) {
    let mut attempts = 0;
    loop {
        let Err(error) = run(&client, &events, &mut attempts).await else {
            return;
        };
        let retry = if error.transient() {
            policy.next_delay(attempts)
        } else {
            None
        };
        let state = if retry.is_some() {
            ConnectionState::Reconnecting
        } else {
            ConnectionState::Disconnected
        };
        if events
            .send(Observation::Signal(state, Some(error)))
            .await
            .is_err()
        {
            return;
        }
        let Some(delay) = retry else {
            return;
        };
        attempts = attempts.saturating_add(1);
        tokio::time::sleep(delay.max(std::time::Duration::from_millis(10))).await;
    }
}

async fn run(
    client: &OMachineClient,
    events: &mpsc::Sender<Observation>,
    attempts: &mut u32,
) -> RuntimeResult<()> {
    let filter = SignalFilter::topics(vec![SignalTopic::Bots]);
    let mut socket = client.connect_signals(filter.clone()).await?;
    if socket.initial_filter() != &filter {
        return Err(RuntimeError::Protocol);
    }
    *attempts = 0;
    events
        .send(Observation::Signal(ConnectionState::Connected, None))
        .await
        .map_err(|_| RuntimeError::Closed)?;
    loop {
        let roster = client
            .bots()
            .roster()
            .await
            .map(|bots| bots.iter().map(BotActivity::from).collect())
            .map_err(RuntimeError::from);
        events
            .send(Observation::Roster(roster))
            .await
            .map_err(|_| RuntimeError::Closed)?;
        // A burst of changes needs one fresh roster. No partial projection is committed.
        let mut changed = false;
        let pause = tokio::time::sleep(std::time::Duration::from_millis(100));
        tokio::pin!(pause);
        loop {
            tokio::select! {
                () = &mut pause, if changed => break,
                frame = socket.recv() => match frame.ok_or(RuntimeError::Interrupted)?? {
                    SignalServerFrame::Signal { .. } | SignalServerFrame::Lagged { .. } => changed = true,
                    SignalServerFrame::Subscribed { .. } => {},
                    SignalServerFrame::Error { .. } => return Err(RuntimeError::Refused),
                }
            }
        }
    }
}

impl SessionHandle {
    pub async fn bot_activity(&self) -> RuntimeResult<Vec<BotActivity>> {
        self.call(|session, resources| Ok(resources.store.bot_activity(&session.pairing)?))
            .await
    }
}
