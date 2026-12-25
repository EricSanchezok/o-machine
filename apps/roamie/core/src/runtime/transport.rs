// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A channel pair and task group belong to one connection attempt. Dropping the group
//! closes the inbox, so a delayed SDK callback cannot reach its successor.

use proto::{
    StreamFrame,
    wire::{DataClientFrame, DataServerFrame},
};
use sdk::{CancelToken, OMachineClient};
use std::sync::Arc;
use tokio::{sync::mpsc, task::JoinSet};

use super::{
    RuntimeConfig, RuntimeError, RuntimeResult, blob::UploadResult, bot, control::RequestLimits,
    machine, server_clock::ServerClock,
};
use crate::contract::{bot::BotActivity, connection::ConnectionState, machine::MachineProfile};

pub(super) enum Observation {
    Connected,
    Frame(DataServerFrame),
    Disconnected(RuntimeError),
    Signal(ConnectionState, Option<RuntimeError>),
    Roster(RuntimeResult<Vec<BotActivity>>),
    RuntimeChanged,
    BotThreadEnded,
    Uploaded(UploadResult),
}

pub(super) struct Transport {
    pub client: Arc<OMachineClient>,
    pub cancelled: CancelToken,
    pub requests: RequestLimits,
    pub server_clock: Arc<ServerClock>,
    commands: mpsc::Sender<DataClientFrame>,
    sender: mpsc::Sender<Observation>,
    inbox: mpsc::Receiver<Observation>,
    tasks: JoinSet<()>,
}

impl Drop for Transport {
    fn drop(&mut self) {
        self.cancelled.cancel();
    }
}

impl Transport {
    pub(super) fn start(
        client: Arc<OMachineClient>,
        profile: MachineProfile,
        config: &RuntimeConfig,
    ) -> Self {
        let (commands, requests) = mpsc::channel(1);
        let (sender, inbox) = mpsc::channel(32);
        let mut tasks = JoinSet::new();
        let events = sender.clone();
        let data = Arc::clone(&client);
        let timeout = config.response_timeout;
        let server_clock = Arc::new(ServerClock::default());
        let handshake_clock = Arc::clone(&server_clock);
        tasks.spawn(async move {
            let result =
                run_data(data, profile, &handshake_clock, requests, &events, timeout).await;
            if let Err(error) = result {
                let _ = events.send(Observation::Disconnected(error)).await;
            }
        });
        Self {
            client,
            commands,
            sender,
            inbox,
            tasks,
            cancelled: CancelToken::new(),
            requests: RequestLimits::new(),
            server_clock,
        }
    }

    pub(super) fn start_signals(&mut self, config: &RuntimeConfig) {
        self.tasks.spawn(bot::watch_activity(
            Arc::clone(&self.client),
            self.sender.clone(),
            config.reconnect.clone(),
        ));
    }

    pub(super) fn spawn(&mut self, operation: impl Future<Output = Observation> + Send + 'static) {
        let events = self.sender.clone();
        self.tasks.spawn(async move {
            let _ = events.send(operation.await).await;
        });
    }

    pub(super) fn send(&self, frame: DataClientFrame) -> RuntimeResult<()> {
        self.commands
            .try_send(frame)
            .map_err(|_| RuntimeError::Interrupted)
    }

    pub(super) async fn next(&mut self) -> Observation {
        loop {
            tokio::select! {
                event = self.inbox.recv() => {
                    return event.unwrap_or(Observation::Disconnected(RuntimeError::Interrupted));
                }
                task = self.tasks.join_next(), if !self.tasks.is_empty() => {
                    if matches!(task, Some(Err(_))) {
                        return Observation::Disconnected(RuntimeError::RuntimeUnavailable);
                    }
                }
            }
        }
    }
}

async fn run_data(
    client: Arc<OMachineClient>,
    profile: MachineProfile,
    server_clock: &ServerClock,
    mut commands: mpsc::Receiver<DataClientFrame>,
    events: &mpsc::Sender<Observation>,
    timeout: std::time::Duration,
) -> RuntimeResult<()> {
    let mut socket = tokio::time::timeout(timeout, async {
        machine::authenticate(&client, &profile, server_clock).await?;
        Ok::<_, RuntimeError>(client.connect_data("mobile").await?)
    })
    .await
    .map_err(|_| RuntimeError::TimedOut)??;
    events
        .send(Observation::Connected)
        .await
        .map_err(|_| RuntimeError::Closed)?;
    loop {
        let incoming = tokio::select! {
            command = commands.recv() => {
                let Some(frame) = command else { return Ok(()) };
                socket.send_frame(&frame).await?;
                continue;
            }
            frame = socket.recv() => frame.ok_or(RuntimeError::Interrupted)?,
        };
        let mut frame = incoming.map_err(RuntimeError::stream_failure)?;
        if let DataServerFrame::Stream { turn_id, frame } = &mut frame {
            match frame {
                StreamFrame::Text { .. } | StreamFrame::Reasoning { .. } => continue,
                StreamFrame::Error { code, .. } if *turn_id == 0 && code == "unauthorized" => {
                    return Err(crate::RoamieError::TokenRevoked.into());
                }
                // Keep the step identity and only the released send receipt needed for speech.
                StreamFrame::CapabilityCall { name, args, .. } => {
                    *name = String::new();
                    *args = proto::Value::Null;
                }
                StreamFrame::CapabilityResult {
                    name,
                    parts,
                    is_error,
                    staged,
                    ..
                } if *is_error || *staged || name != proto::capability::KERNEL_CAPABILITY_SEND => {
                    *name = String::new();
                    *parts = Vec::new();
                }
                _ => {}
            }
        }
        events
            .send(Observation::Frame(frame))
            .await
            .map_err(|_| RuntimeError::Closed)?;
    }
}
