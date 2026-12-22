// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Keep a live command handle separate from independently cancellable observers.
//! Only materialize historical bodies on explicit reads of a held timeline.

use super::{MediaCancellation, SessionHandle, media::NativeReader};
use crate::{
    BridgeError, Failure,
    callbacks::MediaReader,
    executor::{Cursor, execute},
    types::{
        BotActivity, BotDirectoryPage, BotInstructionReceipt, BotPreview, BotQuery, BotRow,
        ConnectionState, MessageDraft, Priority, SessionId, UploadedBlob,
    },
};
use o_machine_roamie_core::{RoamieError, runtime};
use std::sync::Arc;

mod focus;
use focus::BotFocus;

#[derive(uniffi::Object)]
pub struct BotThread {
    session_id: SessionId,
    bot_id: String,
    focus: BotFocus,
}

#[derive(uniffi::Object)]
pub struct BotSubscription {
    session_id: SessionId,
    bot_id: String,
    cursor: Option<Arc<Cursor<runtime::BotThread>>>,
    focus: Arc<proto::CancelToken>,
}

#[derive(uniffi::Object)]
pub struct BotInstruction {
    instruction: runtime::BotInstruction,
}

#[derive(uniffi::Object)]
pub struct BotTimeline {
    pub(super) timeline: o_machine_roamie_core::BotTimeline,
    focus: Arc<proto::CancelToken>,
}

#[derive(uniffi::Record)]
pub struct BotThreadSnapshot {
    pub session_id: SessionId,
    pub bot_id: String,
    pub connection: ConnectionState,
    pub error: Option<Failure>,
    pub activity: Option<BotActivity>,
    pub timeline: Option<Arc<BotTimeline>>,
}

#[uniffi::export]
impl SessionHandle {
    pub async fn bot_activity(&self) -> Result<Vec<BotActivity>, BridgeError> {
        Ok(self
            .session
            .bot_activity()
            .await?
            .into_iter()
            .map(Into::into)
            .collect())
    }

    pub async fn query_bots(&self, query: BotQuery) -> Result<BotDirectoryPage, BridgeError> {
        let session = self.session.clone();
        let query = query.try_into()?;
        execute(async move { Ok(session.query_bots(query).await?.into()) }).await
    }

    pub async fn spawn_bot(&self, name: String, role: String) -> Result<BotActivity, BridgeError> {
        let session = self.session.clone();
        execute(async move { Ok(session.spawn_bot(name, role).await?.into()) }).await
    }

    /// The mobile host has an explicit recipient. Staging and sending must
    /// not acquire or replace the foreground timeline.
    pub async fn upload_bot_attachment(
        &self,
        mime: String,
        name: Option<String>,
        size_bytes: u64,
        reader: Box<dyn MediaReader>,
        cancellation: Arc<MediaCancellation>,
    ) -> Result<UploadedBlob, BridgeError> {
        let session = self.session.clone();
        execute(async move {
            let (upload, _stop_reading) =
                NativeReader::for_upload(mime, name, size_bytes, reader, &cancellation, None)?;
            Ok(cancellation
                .run(Box::pin(session.upload_bot_attachment(upload)))
                .await?
                .into())
        })
        .await
    }

    pub async fn send_bot_share(
        &self,
        bot_id: String,
        share_id: String,
        draft: MessageDraft,
    ) -> Result<BotInstructionReceipt, BridgeError> {
        let session = self.session.clone();
        let bot = bot_id.try_into()?;
        let share = share_id.try_into()?;
        let content = draft.try_into()?;
        execute(async move { Ok(session.send_bot_share(&bot, share, &content).await?.into()) })
            .await
    }

    pub async fn send_bot_composition(
        &self,
        bot_id: String,
        revision: String,
        uploads: Vec<UploadedBlob>,
    ) -> Result<BotInstructionReceipt, BridgeError> {
        let session = self.session.clone();
        let bot = bot_id.try_into()?;
        let revision = revision.try_into()?;
        let uploads = uploads
            .into_iter()
            .map(TryInto::try_into)
            .collect::<Result<_, _>>()?;
        execute(async move {
            Ok(session
                .send_bot_composition(&bot, revision, uploads)
                .await?
                .into())
        })
        .await
    }

    pub async fn open_bot(&self, bot_id: String) -> Result<Arc<BotThread>, BridgeError> {
        let thread = self.session.open_bot(bot_id.try_into()?).await?;
        Ok(Arc::new(BotThread {
            bot_id: thread.bot_id().to_string(),
            focus: BotFocus::new(thread),
            session_id: self.id(),
        }))
    }
}

#[uniffi::export]
impl BotThread {
    pub fn bot_id(&self) -> String {
        self.bot_id.clone()
    }

    /// Release this opening and all its observers. Remote Bot work continues.
    pub fn leave(&self) {
        self.focus.leave();
    }

    pub fn subscribe(&self) -> Arc<BotSubscription> {
        Arc::new(BotSubscription {
            cursor: self.focus.subscribe(),
            focus: self.focus.identity().clone(),
            session_id: self.session_id.clone(),
            bot_id: self.bot_id(),
        })
    }

    pub async fn load_earlier(
        &self,
        snapshot: Arc<BotTimeline>,
        limit: u32,
    ) -> Result<Arc<BotTimeline>, BridgeError> {
        if !Arc::ptr_eq(&snapshot.focus, self.focus.identity()) {
            return Err(RoamieError::StaleOperation.into());
        }
        self.focus
            .run_while_open(move |thread| async move {
                let mut timeline = snapshot.timeline.clone();
                thread.load_earlier(&mut timeline, limit as usize).await?;
                Ok(Arc::new(BotTimeline {
                    timeline,
                    focus: snapshot.focus.clone(),
                }))
            })
            .await
    }

    pub async fn upload_attachment(
        &self,
        mime: String,
        name: Option<String>,
        size_bytes: u64,
        reader: Box<dyn MediaReader>,
        cancellation: Arc<MediaCancellation>,
    ) -> Result<UploadedBlob, BridgeError> {
        let focus_ended = self.focus.identity().clone();
        self.focus
            .run_while_open(move |thread| async move {
                let (upload, _stop_reading) = NativeReader::for_upload(
                    mime,
                    name,
                    size_bytes,
                    reader,
                    &cancellation,
                    Some(focus_ended),
                )?;
                Ok(cancellation
                    .run(Box::pin(thread.upload_attachment(upload)))
                    .await?
                    .into())
            })
            .await
    }

    pub fn prepare_instruction(
        &self,
        draft: MessageDraft,
        priority: Priority,
    ) -> Result<Arc<BotInstruction>, BridgeError> {
        let instruction = self
            .focus
            .open_thread()?
            .prepare_instruction(&draft.try_into()?, priority.into())?;
        Ok(Arc::new(BotInstruction { instruction }))
    }

    pub async fn send_instruction(
        &self,
        prepared: Arc<BotInstruction>,
    ) -> Result<BotInstructionReceipt, BridgeError> {
        self.focus
            .run_while_open(move |thread| async move {
                Ok(thread.send_instruction(&prepared.instruction).await?.into())
            })
            .await
    }

    pub async fn send_composition(
        &self,
        revision: String,
        uploads: Vec<UploadedBlob>,
    ) -> Result<BotInstructionReceipt, BridgeError> {
        let revision = revision.try_into()?;
        let uploads = uploads
            .into_iter()
            .map(TryInto::try_into)
            .collect::<Result<_, _>>()?;
        self.focus
            .run_while_open(move |thread| async move {
                Ok(thread.send_composition(revision, uploads).await?.into())
            })
            .await
    }

    pub async fn release_composition(&self, revision: String) -> Result<(), BridgeError> {
        let revision = revision.try_into()?;
        self.focus
            .run_while_open(move |thread| async move { thread.release_composition(revision).await })
            .await
    }

    pub async fn rename(&self, name: String) -> Result<BotActivity, BridgeError> {
        self.focus
            .run_while_open(move |thread| async move { Ok(thread.rename(name).await?.into()) })
            .await
    }

    pub async fn stop(&self) -> Result<bool, BridgeError> {
        self.focus
            .run_while_open(|thread| async move { thread.stop().await })
            .await
    }

    pub async fn close_permanently(&self) -> Result<BotActivity, BridgeError> {
        self.focus
            .run_while_open(|thread| async move { Ok(thread.close_permanently().await?.into()) })
            .await
    }
}

impl BotSubscription {
    fn active_cursor(&self) -> Result<Arc<Cursor<runtime::BotThread>>, BridgeError> {
        self.cursor
            .clone()
            .ok_or_else(|| RoamieError::OperationCancelled.into())
    }

    fn project(&self, state: runtime::BotThreadSnapshot) -> BotThreadSnapshot {
        BotThreadSnapshot {
            session_id: self.session_id.clone(),
            bot_id: self.bot_id.clone(),
            connection: state.connection.into(),
            error: state.error.map(Into::into),
            activity: state.activity.map(Into::into),
            timeline: state.timeline.map(|timeline| {
                Arc::new(BotTimeline {
                    timeline,
                    focus: self.focus.clone(),
                })
            }),
        }
    }
}

#[uniffi::export]
impl BotSubscription {
    pub async fn latest(&self) -> Result<BotThreadSnapshot, BridgeError> {
        let cursor = self.active_cursor()?;
        let state =
            execute(async move { cursor.read(async |thread| thread.snapshot().await).await })
                .await?;
        Ok(self.project(state))
    }

    pub async fn changed(&self) -> Result<BotThreadSnapshot, BridgeError> {
        let cursor = self.active_cursor()?;
        let state =
            execute(async move { cursor.read(async |thread| thread.changed().await).await })
                .await?;
        Ok(self.project(state))
    }

    pub fn cancel(&self) {
        if let Some(cursor) = &self.cursor {
            cursor.cancel();
        }
    }
}

#[uniffi::export]
impl BotTimeline {
    pub fn next_before(&self) -> Option<String> {
        self.timeline.next_before().map(Into::into)
    }

    pub fn preview(&self) -> Option<BotPreview> {
        self.timeline.preview().map(Into::into)
    }

    pub async fn rows(self: Arc<Self>) -> Result<Vec<BotRow>, BridgeError> {
        execute(async move { Ok(self.timeline.rows().into_iter().map(Into::into).collect()) }).await
    }
}
