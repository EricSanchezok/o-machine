// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Display values shared by the Kotlin and Swift hosts. A change event only
//! invalidates a view. The host reads the current generation again before use.
//! This boundary has no SDK operation names, bearer tokens, URLs or paths.

mod actions;

use super::{BotTimeline, RoamieRuntimeHandle};
use crate::{BridgeError, Failure, FailureCode, executor::execute, types::cancellable_turn_ids};
use o_machine_roamie_core::{
    RoamieError,
    contract::{
        avatar::AvatarIntent,
        bot::BotActivity,
        chat::{ChatMessage, HistoryProgress, TrajectoryState},
        connection::SessionEnvironment,
        delivery::OutboxEntry,
        events::SessionSnapshot,
        identifiers::{LocalAttachmentId, LocalMessageId},
        voice::VoiceSnapshot,
    },
    runtime::{ProgressStatus, RuntimeError, RuntimeResult, UploadProgress},
    storage::{Pairing, StagedAttachmentMetadata},
};
use serde::Serialize;
use std::{collections::BTreeMap, sync::Arc};

pub(super) fn encode(value: &impl Serialize) -> RuntimeResult<String> {
    serde_json::to_string(value).map_err(|_| RuntimeError::Protocol)
}

#[derive(Serialize)]
struct PairedMachine<'a> {
    instance_id: String,
    display_name: &'a str,
    machine_id: &'a str,
    source_id: &'a str,
    control: bool,
    blocked_outbox_count: Option<u64>,
}

impl<'a> From<&'a Pairing> for PairedMachine<'a> {
    fn from(pairing: &'a Pairing) -> Self {
        Self {
            instance_id: pairing.instance_id(),
            display_name: &pairing.profile().display_name,
            machine_id: pairing.channel().machine_id.as_str(),
            source_id: pairing.channel().source_id.as_str(),
            control: pairing.profile().planes.control,
            blocked_outbox_count: pairing.blocked_outbox_count(),
        }
    }
}

#[derive(Serialize)]
struct Upload {
    message: String,
    attachment: String,
    bytes: u64,
    total: u64,
    error: Option<FailureCode>,
}

impl From<&UploadProgress> for Upload {
    fn from(value: &UploadProgress) -> Self {
        Self {
            message: value.id.message.into(),
            attachment: value.id.attachment.into(),
            bytes: value.bytes_streamed,
            total: value.total_bytes,
            error: None,
        }
    }
}

#[derive(Serialize)]
struct PendingFile {
    name: Option<String>,
    mime: String,
    size_bytes: usize,
}

impl From<StagedAttachmentMetadata> for PendingFile {
    fn from(file: StagedAttachmentMetadata) -> Self {
        let name = file
            .name
            .as_deref()
            .and_then(|name| name.rsplit(['/', '\\']).next())
            .map(|name| {
                name.chars()
                    .filter(|character| {
                        let directional = matches!(
                            character,
                            '\u{061c}' | '\u{200e}' | '\u{200f}' |
                            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                        );
                        !character.is_control() && !directional
                    })
                    .take(180)
                    .collect::<String>()
            })
            .filter(|name| !name.trim().is_empty());
        let mime = file.mime.split(';').next().unwrap_or_default().to_owned();
        Self {
            name,
            mime,
            size_bytes: file.size_bytes,
        }
    }
}

#[derive(Serialize)]
struct PendingMessage<'a> {
    #[serde(flatten)]
    entry: &'a OutboxEntry,
    staged_files: BTreeMap<LocalAttachmentId, PendingFile>,
}

#[derive(Serialize)]
struct Conversation<'a> {
    generation: String,
    revision: u32,
    environment: &'a SessionEnvironment,
    messages: &'a [ChatMessage],
    history: &'a HistoryProgress,
    turns: &'a [TrajectoryState],
    cancellable_turn_ids: Vec<String>,
    pending: Vec<PendingMessage<'a>>,
    voice: &'a VoiceSnapshot,
    avatar: AvatarIntent,
}

impl<'a> Conversation<'a> {
    fn new(view: &'a SessionSnapshot, staged: Vec<StagedAttachmentMetadata>) -> Self {
        let mut files: BTreeMap<LocalMessageId, BTreeMap<LocalAttachmentId, PendingFile>> =
            BTreeMap::new();
        for file in staged {
            files
                .entry(file.local_message_id)
                .or_default()
                .insert(file.attachment_id, file.into());
        }
        let pending = view
            .chat
            .visible_pending_messages()
            .map(|entry| PendingMessage {
                entry,
                staged_files: files
                    .remove(&entry.message.local_message_id)
                    .unwrap_or_default(),
            })
            .collect();
        Self {
            generation: view.version.session_id.generation.into(),
            revision: view.version.revision,
            environment: &view.environment,
            messages: &view.chat.messages,
            history: &view.chat.history,
            turns: &view.chat.active_trajectories,
            cancellable_turn_ids: cancellable_turn_ids(view),
            pending,
            voice: &view.voice,
            avatar: view.avatar,
        }
    }
}

#[derive(Serialize)]
struct Home<'a> {
    machines: Vec<PairedMachine<'a>>,
    active: Option<String>,
    session: Option<Conversation<'a>>,
    bots: Vec<BotActivity>,
    uploads: Vec<Upload>,
    progress: Option<ProgressStatus>,
    failure: Option<FailureCode>,
}

#[uniffi::export]
impl RoamieRuntimeHandle {
    pub async fn home_view(&self) -> Result<String, BridgeError> {
        let runtime = self.runtime.clone();
        execute(async move {
            let pairings = runtime.pairings().await?;
            let status = runtime.status();
            let mut view = Home {
                machines: pairings.iter().map(PairedMachine::from).collect(),
                active: None,
                session: None,
                bots: Vec::new(),
                uploads: Vec::new(),
                progress: status.progress,
                failure: status.last_error.map(|error| Failure::from(error).code),
            };
            let Some(session) = runtime.current_session() else {
                return encode(&view);
            };
            // An expired session cannot authorize even a read of its instance.
            // Still return the directory so the user can resolve a blocked queue.
            if status
                .environment
                .is_none_or(|env| env.require_authenticated().is_err())
            {
                return encode(&view);
            }
            let instance = session.pairing_instance_id().await?;
            let pairing = pairings
                .iter()
                .find(|p| p.instance_id() == instance)
                .ok_or(RoamieError::StaleSession)?;
            if pairing.blocked_outbox_count().is_some() {
                return encode(&view);
            }
            let (snapshot, staged) = session.snapshot_with_attachment_metadata().await?;
            if snapshot.environment.require_authenticated().is_err() {
                // Do not publish cached transcript data after a revocation.
                return encode(&view);
            }
            if status.version.as_ref().map(|v| &v.session_id) != Some(session.id()) {
                return Err(RoamieError::StaleSession.into());
            }
            if pairing.profile().planes.control {
                view.bots = session.bot_activity().await?;
                // Progress and failures are observed on adjacent worker ticks. A
                // later failure supersedes an in-flight row for the same attachment.
                let mut uploads: BTreeMap<_, _> = status
                    .upload_progress
                    .iter()
                    .map(|progress| (progress.id, Upload::from(progress)))
                    .collect();
                for failure in session.upload_failures().await? {
                    uploads.insert(
                        failure.id,
                        Upload {
                            message: failure.id.message.into(),
                            attachment: failure.id.attachment.into(),
                            bytes: 0,
                            total: 0,
                            error: Some(Failure::from(failure.error).code),
                        },
                    );
                }
                view.uploads = uploads.into_values().collect();
            }
            // The generation can survive a terminal denial. Recheck both
            // facts after the last asynchronous read before exposing a chat.
            let current = runtime.status();
            if current.version.as_ref().map(|v| &v.session_id) != Some(session.id())
                || current
                    .environment
                    .is_none_or(|env| env.require_authenticated().is_err())
            {
                return Err(RoamieError::StaleSession.into());
            }
            view.active = Some(instance);
            view.session = Some(Conversation::new(&snapshot, staged));
            encode(&view)
        })
        .await
    }
}

#[uniffi::export]
impl BotTimeline {
    pub async fn process_view(self: Arc<Self>) -> Result<String, BridgeError> {
        execute(async move {
            let timeline = &self.timeline;
            encode(&serde_json::json!({
                "bot_id": timeline.bot_id(),
                "generation": timeline.session_id().generation,
                "next_before": timeline.next_before(),
                "rows": timeline.rows(),
                "preview": timeline.preview(),
            }))
        })
        .await
    }
}

#[derive(Serialize)]
struct ChannelPage {
    messages: Vec<ChatMessage>,
    next_before: Option<o_machine_roamie_core::contract::identifiers::ChannelEventId>,
}
