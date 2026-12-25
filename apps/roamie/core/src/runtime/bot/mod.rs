// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One lightweight session roster and an optional focused execution subscription.

mod commands;
mod delivery;
mod stream;
mod thread;

pub use commands::BotDirectoryPage;
pub use delivery::{BotInstruction, BotInstructionReceipt};
pub(super) use thread::BotThreads;
pub use thread::{BotThread, BotThreadSnapshot};

use super::{RuntimeError, RuntimeResult, SessionHandle, transport::Observation};
use crate::contract::{bot::BotActivity, connection::ConnectionState};
use proto::{
    Signal, SignalFilter, SignalTopic, signal::RuntimeChangeKind, wire::SignalServerFrame,
};
use sdk::{OMachineClient, ReconnectPolicy, SignalConnection};
use std::{sync::Arc, time::Duration};
use tokio::sync::mpsc;

const REFRESH_WINDOW: Duration = Duration::from_millis(100);

// Control accepts aliases, but subscriptions and confirmed deliveries must
// agree on one canonical Bot ID.
fn require_exact_bot_id(bot_id: &proto::BotId) -> RuntimeResult<()> {
    if bot_id.starts_with("bot:") || bot_id.trim() != bot_id.as_str() {
        return Err(crate::RoamieError::InvalidIdentifier.into());
    }
    Ok(())
}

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
        if error.ends_authentication() {
            let _ = events.send(Observation::Disconnected(error)).await;
            return;
        }
        let retry = error.retry_delay(&policy, attempts);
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
        tokio::time::sleep(delay).await;
    }
}

async fn run(
    client: &OMachineClient,
    events: &mpsc::Sender<Observation>,
    attempts: &mut u32,
) -> RuntimeResult<()> {
    let filter = SignalFilter::topics(vec![SignalTopic::Bots, SignalTopic::Runtime]);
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
        if let Err(error) = roster
            && error.ends_authentication()
        {
            return Err(error);
        }
        events
            .send(Observation::Roster(roster))
            .await
            .map_err(|_| RuntimeError::Closed)?;
        // Start on the first change. Further signals cannot postpone the refresh.
        wait_for_change(&mut socket, events).await?;
        let window = tokio::time::sleep(REFRESH_WINDOW);
        tokio::pin!(window);
        loop {
            tokio::select! {
                biased;
                () = &mut window => break,
                change = wait_for_change(&mut socket, events) => change?,
            }
        }
    }
}

async fn wait_for_change(
    socket: &mut SignalConnection,
    events: &mpsc::Sender<Observation>,
) -> RuntimeResult<()> {
    loop {
        let frame = receive(socket).await?;
        match frame {
            SignalServerFrame::Signal {
                signal:
                    Signal::RuntimeChanged {
                        kind: RuntimeChangeKind::ControlNamespaces | RuntimeChangeKind::Extensions,
                    },
                ..
            } => {
                events
                    .send(Observation::RuntimeChanged)
                    .await
                    .map_err(|_| RuntimeError::Closed)?;
            }
            SignalServerFrame::Signal {
                signal: Signal::RuntimeChanged { .. },
                ..
            } => {}
            SignalServerFrame::Lagged { .. } => {
                events
                    .send(Observation::RuntimeChanged)
                    .await
                    .map_err(|_| RuntimeError::Closed)?;
                return Ok(());
            }
            SignalServerFrame::Signal { .. } => return Ok(()),
            _ => {}
        }
    }
}

async fn receive(socket: &mut SignalConnection) -> RuntimeResult<SignalServerFrame> {
    let frame = socket
        .recv()
        .await
        .ok_or(RuntimeError::Interrupted)?
        .map_err(RuntimeError::stream_failure)?;
    if let SignalServerFrame::Error { code, .. } = &frame {
        return Err(match code.as_str() {
            "unauthorized" => crate::RoamieError::TokenRevoked.into(),
            "forbidden" => RuntimeError::PermissionDenied,
            _ => RuntimeError::Refused,
        });
    }
    Ok(frame)
}

impl SessionHandle {
    pub async fn bot_activity(&self) -> RuntimeResult<Vec<BotActivity>> {
        self.call(|session, resources| {
            let environment = session.stored.chat()?.environment();
            environment.require_authenticated()?;
            if !environment.planes.control {
                return Err(RuntimeError::PermissionDenied);
            }
            Ok(resources.store.bot_activity(&session.pairing)?)
        })
        .await
    }
}

pub(super) async fn verified_activity(
    client: &OMachineClient,
    id: &proto::BotId,
) -> RuntimeResult<BotActivity> {
    // The roster is bounded, so a missing summary cannot disprove access.
    let record = client
        .bots()
        .get(id)
        .await?
        .filter(|record| record.id == *id)
        .ok_or(RuntimeError::Refused)?;
    Ok(BotActivity::from(&proto::store::BotSummary::from(&record)))
}
