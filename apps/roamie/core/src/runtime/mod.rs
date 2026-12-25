// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One mobile session owner per host. The host supplies a Tokio runtime with I/O and timers.
//! Native audio sinks enqueue work and return promptly. They must not reenter the worker.

mod answers;
mod attachments;
mod blob;
mod bot;
mod channels;
mod chat;
mod composition;
mod control;
mod downloads;
mod error;
mod extension;
mod images;
mod lifecycle;
mod location;
mod machine;
mod media_link;
mod media_upload;
mod oracle;
mod progress;
mod push;
mod selection;
mod server_clock;
mod services;
mod session;
mod speech;
mod transport;
mod upload_budget;
mod uploads;
mod voice;
mod worker;

pub use bot::{
    BotDirectoryPage, BotInstruction, BotInstructionReceipt, BotThread, BotThreadSnapshot,
};
pub use channels::{ReadOnlyChannel, ReadOnlyPage};
pub use downloads::MediaChunk;
pub use error::{RuntimeError, RuntimeResult};
pub use images::{photo_thumbnail, prepare_photo, preview_original_photo};
pub use lifecycle::HostState;
pub use location::{LocationPurpose, LocationReading, LocationSensor};
pub use machine::MobilePlatform;
pub use media_link::MediaLink;
pub use media_upload::MediaUpload;
pub use om_ext_location::contract::{LocationFix, LocationPermission};
pub use om_ext_todo::completion::{CompletionReview, CompletionTarget};
pub use om_ext_ui::client::{AnswerRequest, AnswerView};
pub use oracle::{ModelChange, ModelSettings, ModelSlot};
pub use progress::{ProgressDestination, ProgressStatus};
pub use push::{PushEnrollment, recognizes_notification};
pub use services::{ServiceOperation, ServiceView};
pub use speech::{
    SpeechDirectory, SpeechProfile, SpeechReading, SpeechTarget, UtteranceOutcome,
    append_part_text, split_for_reading,
};
pub use uploads::{UploadFailure, UploadId, UploadProgress};
pub use voice::{AudioRequest, VoiceAction};

use std::{sync::Arc, time::Duration};
use tokio::sync::{mpsc, oneshot, watch};

use crate::{
    contract::{
        connection::SessionEnvironment,
        events::{SessionSnapshot, SnapshotVersion},
        machine::SessionId,
    },
    layout::RoamieLayout,
    storage::SecretVault,
};
use worker::{Command, Worker};

/// These limits are local to a mobile host. The SDK owns network backoff and wire limits.
#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    pub history_window: usize,
    pub sync_page_size: u32,
    /// Direct Bot and staged channel bodies share this limit across session changes.
    pub concurrent_uploads: usize,
    /// Combined body budget. A single larger attachment can still run on its own.
    pub upload_memory_budget_bytes: usize,
    pub media_budget_bytes: usize,
    pub response_timeout: Duration,
    pub reply_wait_timeout: Duration,
    pub idle_interval: Duration,
    pub reconnect: sdk::ReconnectPolicy,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            history_window: 200,
            sync_page_size: 100,
            concurrent_uploads: 4,
            upload_memory_budget_bytes: proto::DEFAULT_MAX_BLOB_UPLOAD_BYTES,
            media_budget_bytes: 64 * 1024 * 1024,
            response_timeout: Duration::from_secs(30),
            reply_wait_timeout: Duration::from_secs(120),
            idle_interval: Duration::from_secs(60),
            reconnect: sdk::ReconnectPolicy::default(),
        }
    }
}

impl RuntimeConfig {
    fn validate(&self) -> RuntimeResult<()> {
        let durations = [
            self.response_timeout,
            self.reply_wait_timeout,
            self.idle_interval,
            self.reconnect.initial_delay,
            self.reconnect.max_delay,
        ];
        if !(1..=1000).contains(&self.history_window)
            || !(1..=1000).contains(&self.sync_page_size)
            || !(1..=4).contains(&self.concurrent_uploads)
            || self.upload_memory_budget_bytes == 0
            || self.reconnect.initial_delay > self.reconnect.max_delay
            || durations
                .iter()
                .any(|value| !(Duration::from_millis(1)..=Duration::from_hours(24)).contains(value))
        {
            return Err(RuntimeError::InvalidConfiguration);
        }
        Ok(())
    }
}

fn now_ms() -> RuntimeResult<i64> {
    use std::time::{SystemTime, UNIX_EPOCH};
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| RuntimeError::RuntimeUnavailable)?;
    i64::try_from(elapsed.as_millis()).map_err(|_| RuntimeError::RuntimeUnavailable)
}

/// Coalescing notifications never contain message bodies, native work or credentials.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RuntimeStatus {
    pub version: Option<SnapshotVersion>,
    pub environment: Option<SessionEnvironment>,
    pub history: Option<crate::contract::chat::HistoryProgress>,
    pub voice: Option<crate::contract::voice::VoiceSnapshot>,
    pub last_error: Option<RuntimeError>,
    pub signal_error: Option<RuntimeError>,
    pub bot_revision: u64,
    pub progress: Option<ProgressStatus>,
    /// First failure in draft order. Use the revision to refresh the complete list.
    pub upload_error: Option<UploadFailure>,
    pub upload_revision: u64,
    /// Current attempts only. Match progress by ID within this generation.
    pub upload_progress: Vec<UploadProgress>,
    pub maintenance_error: Option<RuntimeError>,
}

/// Each observer receives an owned copy. It cannot hold a read lock across a
/// call to the worker and accidentally block the next publication.
pub struct StatusSubscription(watch::Receiver<RuntimeStatus>);

impl StatusSubscription {
    pub fn latest(&mut self) -> RuntimeStatus {
        self.0.borrow_and_update().clone()
    }

    pub async fn changed(&mut self) -> RuntimeResult<RuntimeStatus> {
        self.0.changed().await.map_err(|_| RuntimeError::Closed)?;
        Ok(self.latest())
    }

    pub async fn wait_for(
        &mut self,
        predicate: impl Fn(&RuntimeStatus) -> bool,
    ) -> RuntimeResult<RuntimeStatus> {
        let mut status = self.latest();
        while !predicate(&status) {
            status = self.changed().await?;
        }
        Ok(status)
    }
}

/// Clones share the same worker and command limit.
#[derive(Clone)]
pub struct RoamieRuntime {
    commands: mpsc::Sender<Command>,
    status: watch::Receiver<RuntimeStatus>,
    notifications: Arc<push::Coordination>,
}

/// A capability for exactly one generation. Obtain a new handle after a version change of session ID.
#[derive(Clone)]
pub struct SessionHandle {
    runtime: RoamieRuntime,
    id: SessionId,
}

impl RoamieRuntime {
    pub async fn open(
        layout: RoamieLayout,
        vault: Arc<dyn SecretVault>,
        host: HostState,
        config: RuntimeConfig,
        audio: impl Fn(AudioRequest) + Send + 'static,
    ) -> RuntimeResult<Self> {
        config.validate()?;
        let handle =
            tokio::runtime::Handle::try_current().map_err(|_| RuntimeError::RuntimeUnavailable)?;
        let (commands, requests) = mpsc::channel(32);
        let (updates, status) = watch::channel(RuntimeStatus::default());
        let (ready, started) = oneshot::channel();
        std::thread::Builder::new()
            .name("roamie-storage".to_owned())
            .spawn(move || {
                let worker = Worker::open(&layout, vault, host, config, Box::new(audio), updates);
                match worker {
                    Ok(mut worker) => {
                        worker.settle();
                        if ready.send(Ok(())).is_ok() {
                            handle.block_on(worker.run(requests));
                        }
                    }
                    Err(error) => {
                        let _ = ready.send(Err(error));
                    }
                }
            })
            .map_err(|_| RuntimeError::RuntimeUnavailable)?;
        started.await.map_err(|_| RuntimeError::Closed)??;
        let runtime = Self {
            commands,
            status,
            notifications: Arc::default(),
        };
        push::observe_visibility(&runtime);
        Ok(runtime)
    }

    pub fn subscribe(&self) -> StatusSubscription {
        StatusSubscription(self.status.clone())
    }

    pub fn status(&self) -> RuntimeStatus {
        self.status.borrow().clone()
    }

    pub fn current_session(&self) -> Option<SessionHandle> {
        self.status
            .borrow()
            .version
            .as_ref()
            .map(|version| SessionHandle {
                runtime: self.clone(),
                id: version.session_id.clone(),
            })
    }

    async fn call<T: Send + 'static>(
        &self,
        action: impl FnOnce(&mut Worker) -> RuntimeResult<T> + Send + 'static,
    ) -> RuntimeResult<T> {
        let (reply, result) = oneshot::channel();
        self.commands
            .send(Box::new(move |worker| {
                let answer = action(worker);
                worker.settle();
                let _ = reply.send(answer);
            }))
            .await
            .map_err(|_| RuntimeError::Closed)?;
        result.await.map_err(|_| RuntimeError::Closed)?
    }

    /// Stop accepting work, discard transports, interrupt native audio and wait for the owner to exit.
    pub async fn shutdown(&self) -> RuntimeResult<()> {
        self.call(|worker| {
            worker.stopping = true;
            worker.deactivate();
            Ok(())
        })
        .await?;
        self.commands.closed().await;
        Ok(())
    }
}

impl SessionHandle {
    pub const fn id(&self) -> &SessionId {
        &self.id
    }

    /// Identifies this pairing, including its credential generation, for native indexes.
    pub async fn pairing_instance_id(&self) -> RuntimeResult<String> {
        self.call(|session, _| Ok(session.pairing.instance_id()))
            .await
    }

    async fn call<T: Send + 'static>(
        &self,
        action: impl FnOnce(&mut session::Session, &mut worker::Resources) -> RuntimeResult<T>
        + Send
        + 'static,
    ) -> RuntimeResult<T> {
        let expected = self.id.clone();
        self.runtime
            .call(move |worker| worker.with_session(&expected, action))
            .await
    }

    pub async fn snapshot(&self) -> RuntimeResult<SessionSnapshot> {
        self.call(|session, _| Ok(session.stored.chat()?.snapshot()))
            .await
    }

    /// Read staging metadata at the same revision as the pending message.
    /// Bytes and filesystem handles stay with the storage owner.
    pub async fn snapshot_with_attachment_metadata(
        &self,
    ) -> RuntimeResult<(
        SessionSnapshot,
        Vec<crate::storage::StagedAttachmentMetadata>,
    )> {
        self.call(|session, _| {
            let snapshot = session.stored.chat()?.snapshot();
            let files = if snapshot.environment.require_authenticated().is_ok() {
                session.stored.staged_metadata().to_vec()
            } else {
                Vec::new()
            };
            Ok((snapshot, files))
        })
        .await
    }

    pub async fn end(&self) -> RuntimeResult<()> {
        let id = self.id.clone();
        self.runtime
            .call(move |worker| {
                if worker
                    .selection
                    .active()
                    .is_none_or(|session| session.id != id)
                {
                    return Err(crate::RoamieError::StaleSession.into());
                }
                worker.deactivate();
                Ok(())
            })
            .await
    }
}
