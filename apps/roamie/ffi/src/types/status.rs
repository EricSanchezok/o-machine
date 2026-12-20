// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Coalesced invalidation and progress. No message bodies, audio effects or signed URLs.

use super::{SessionEnvironment, SessionId, SynchronizationState, VoiceSnapshot};
use crate::Failure;
use o_machine_roamie_core::{
    RoamieError,
    contract::{chat, events},
    runtime,
};

#[derive(Clone, Copy, uniffi::Record)]
pub struct ProjectionRevisions {
    pub conversation: u32,
    pub trajectories: u32,
    pub voice: u32,
    pub environment: u32,
}

#[derive(Clone, uniffi::Record)]
pub struct SnapshotVersion {
    pub session_id: SessionId,
    pub revision: u32,
    pub projections: ProjectionRevisions,
}

impl From<events::SnapshotVersion> for SnapshotVersion {
    fn from(value: events::SnapshotVersion) -> Self {
        let revisions = value.projections;
        Self {
            session_id: (&value.session_id).into(),
            revision: value.revision,
            projections: ProjectionRevisions {
                conversation: revisions.conversation,
                trajectories: revisions.trajectories,
                voice: revisions.voice,
                environment: revisions.environment,
            },
        }
    }
}

#[derive(Clone, uniffi::Record)]
pub struct EarlierPage {
    pub before: Option<String>,
}

#[derive(Clone, uniffi::Record)]
pub struct HistoryProgress {
    pub last_seen_event_id: Option<String>,
    pub last_synchronized_event_id: Option<String>,
    pub oldest_loaded_event_id: Option<String>,
    pub earlier_page: Option<EarlierPage>,
    pub synchronization: SynchronizationState,
}

impl From<chat::HistoryProgress> for HistoryProgress {
    fn from(history: chat::HistoryProgress) -> Self {
        Self {
            last_seen_event_id: history.last_seen_event_id.map(Into::into),
            last_synchronized_event_id: history.last_synchronized_event_id.map(Into::into),
            oldest_loaded_event_id: history.oldest_loaded_event_id.map(Into::into),
            earlier_page: history.earlier_page.map(|page| EarlierPage {
                before: page.before.map(Into::into),
            }),
            synchronization: history.synchronization.into(),
        }
    }
}

#[derive(Clone, PartialEq, Eq, uniffi::Record)]
pub struct UploadId {
    pub message: String,
    pub attachment: String,
}

impl From<runtime::UploadId> for UploadId {
    fn from(id: runtime::UploadId) -> Self {
        Self {
            message: id.message.into(),
            attachment: id.attachment.into(),
        }
    }
}

impl TryFrom<UploadId> for runtime::UploadId {
    type Error = RoamieError;
    fn try_from(id: UploadId) -> Result<Self, Self::Error> {
        Ok(Self {
            message: id.message.try_into()?,
            attachment: id.attachment.try_into()?,
        })
    }
}

#[derive(uniffi::Record)]
pub struct UploadFailure {
    pub id: UploadId,
    pub error: Failure,
}

impl From<runtime::UploadFailure> for UploadFailure {
    fn from(value: runtime::UploadFailure) -> Self {
        Self {
            id: value.id.into(),
            error: value.error.into(),
        }
    }
}

#[derive(uniffi::Record)]
pub struct UploadProgress {
    pub id: UploadId,
    pub attempt: String,
    pub bytes_streamed: u64,
    pub total_bytes: u64,
}

impl From<runtime::UploadProgress> for UploadProgress {
    fn from(value: runtime::UploadProgress) -> Self {
        Self {
            id: value.id.into(),
            attempt: value.attempt.to_string(),
            bytes_streamed: value.bytes_streamed,
            total_bytes: value.total_bytes,
        }
    }
}

/// The only data needed by a system surface. It carries no destination
/// or credential, and the reference alone does not authorize a switch.
#[derive(uniffi::Record)]
pub struct ProgressCard {
    pub reference: String,
    pub observed_at_ms: i64,
    pub expires_at_ms: i64,
    pub running: bool,
}

impl From<runtime::ProgressStatus> for ProgressCard {
    fn from(value: runtime::ProgressStatus) -> Self {
        Self {
            reference: value.reference,
            observed_at_ms: value.observed_at_ms,
            expires_at_ms: value.expires_at_ms,
            running: value.running,
        }
    }
}

#[derive(uniffi::Record)]
pub struct RuntimeStatus {
    pub version: Option<SnapshotVersion>,
    pub environment: Option<SessionEnvironment>,
    pub history: Option<HistoryProgress>,
    pub voice: Option<VoiceSnapshot>,
    pub last_error: Option<Failure>,
    pub signal_error: Option<Failure>,
    pub bot_revision: String,
    pub progress: Option<ProgressCard>,
    pub upload_error: Option<UploadFailure>,
    pub upload_revision: String,
    pub upload_progress: Vec<UploadProgress>,
    pub maintenance_error: Option<Failure>,
}

impl From<runtime::RuntimeStatus> for RuntimeStatus {
    fn from(value: runtime::RuntimeStatus) -> Self {
        Self {
            version: value.version.map(Into::into),
            environment: value.environment.map(Into::into),
            history: value.history.map(Into::into),
            voice: value.voice.map(Into::into),
            last_error: value.last_error.map(Into::into),
            signal_error: value.signal_error.map(Into::into),
            bot_revision: value.bot_revision.to_string(),
            progress: value.progress.map(Into::into),
            upload_error: value.upload_error.map(Into::into),
            upload_revision: value.upload_revision.to_string(),
            upload_progress: value.upload_progress.into_iter().map(Into::into).collect(),
            maintenance_error: value.maintenance_error.map(Into::into),
        }
    }
}
