// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Edit drafts by pairing and submit them through the original session.

use super::{RoamieRuntimeHandle, SessionHandle};
use crate::types::MessageDraft;
use crate::{
    BridgeError,
    executor::execute,
    types::{
        ChatMessage, MessageEnqueueReceipt, MessageReference, SendMessageInput, SessionSnapshot,
        StagedAttachment, UploadFailure, UploadId, VoiceAction, VoiceSnapshot,
    },
};
use o_machine_roamie_core::{
    RoamieError,
    contract::{attachments::HistoryAttachment, identifiers::ChannelEventId},
};

#[derive(uniffi::Record)]
pub struct Composition {
    pub revision: String,
    pub content: MessageDraft,
    pub reply_to: Option<String>,
    pub awaiting_receipt: bool,
}

#[uniffi::export]
impl RoamieRuntimeHandle {
    pub async fn open_composition(
        &self,
        instance: String,
        bot_id: Option<String>,
    ) -> Result<Composition, BridgeError> {
        let draft = self
            .runtime
            .open_composition(instance, bot_id.map(TryInto::try_into).transpose()?)
            .await?;
        Ok(Composition {
            revision: draft.revision.into(),
            content: draft.content.into(),
            reply_to: draft.reply_to.map(Into::into),
            awaiting_receipt: draft.awaiting_receipt,
        })
    }

    pub async fn save_composition(
        &self,
        instance: String,
        bot_id: Option<String>,
        revision: String,
        text: String,
        reply_to: Option<String>,
    ) -> Result<String, BridgeError> {
        Ok(self
            .runtime
            .save_composition(
                instance,
                bot_id.map(TryInto::try_into).transpose()?,
                revision.try_into()?,
                text,
                reply_to.map(TryInto::try_into).transpose()?,
            )
            .await?
            .into())
    }
}

#[uniffi::export]
impl SessionHandle {
    pub async fn enqueue_composition(
        &self,
        revision: String,
        media: Vec<StagedAttachment>,
    ) -> Result<MessageEnqueueReceipt, BridgeError> {
        self.enqueue_composition_with_history(revision, media, "[]".to_owned())
            .await
    }

    pub async fn enqueue_composition_with_history(
        &self,
        revision: String,
        media: Vec<StagedAttachment>,
        references: String,
    ) -> Result<MessageEnqueueReceipt, BridgeError> {
        if references.len() > 16 * 1024 {
            return Err(RoamieError::InvalidAttachment.into());
        }
        let reused: Vec<HistoryAttachment> =
            serde_json::from_str(&references).map_err(|_| RoamieError::InvalidAttachment)?;
        if !reused.is_empty() && media.len() + reused.len() > 8 {
            return Err(RoamieError::InvalidAttachment.into());
        }
        let parts = media
            .into_iter()
            .map(TryInto::try_into)
            .collect::<Result<_, _>>()?;
        Ok(self
            .session
            .enqueue_composition(revision.try_into()?, parts, reused)
            .await?
            .into())
    }

    pub async fn snapshot(&self) -> Result<SessionSnapshot, BridgeError> {
        let session = self.session.clone();
        execute(async move { Ok(session.snapshot().await?.into()) }).await
    }

    pub async fn enqueue(
        &self,
        input: SendMessageInput,
        media: Vec<StagedAttachment>,
    ) -> Result<MessageEnqueueReceipt, BridgeError> {
        let parts = media
            .into_iter()
            .map(TryInto::try_into)
            .collect::<Result<_, _>>()?;
        Ok(self.session.enqueue(input.try_into()?, parts).await?.into())
    }

    pub async fn discard_unsent(&self, local_message_id: String) -> Result<(), BridgeError> {
        Ok(self
            .session
            .discard_unsent(local_message_id.try_into()?)
            .await?)
    }

    pub async fn load_earlier(&self, before: String, limit: u32) -> Result<u64, BridgeError> {
        Ok(self
            .session
            .load_earlier(ChannelEventId::try_from(before)?, limit as usize)
            .await? as u64)
    }

    pub async fn quoted_message(
        &self,
        target: MessageReference,
    ) -> Result<Option<ChatMessage>, BridgeError> {
        let target = target.try_into()?;
        let session = self.session.clone();
        execute(async move { Ok(session.quoted_message(target).await?.map(Into::into)) }).await
    }

    pub async fn cancel_turn(&self, turn_id: String) -> Result<(), BridgeError> {
        let session = self.session.clone();
        execute(async move { session.cancel_turn(turn_id.try_into()?).await }).await
    }

    pub async fn upload_failures(&self) -> Result<Vec<UploadFailure>, BridgeError> {
        Ok(self
            .session
            .upload_failures()
            .await?
            .into_iter()
            .map(Into::into)
            .collect())
    }

    pub async fn retry_upload(&self, id: UploadId) -> Result<bool, BridgeError> {
        Ok(self.session.retry_upload(id.try_into()?).await?)
    }

    pub async fn retry_uploads(&self) -> Result<(), BridgeError> {
        Ok(self.session.retry_uploads().await?)
    }

    pub async fn voice_snapshot(&self) -> Result<VoiceSnapshot, BridgeError> {
        Ok(self.session.voice_snapshot().await?.into())
    }

    pub async fn voice(&self, action: VoiceAction) -> Result<(), BridgeError> {
        Ok(self.session.voice(action.try_into()?).await?)
    }

    pub async fn submit_transcript(
        &self,
        operation_id: String,
        local_message_id: String,
        text: String,
    ) -> Result<MessageEnqueueReceipt, BridgeError> {
        Ok(self
            .session
            .submit_transcript(operation_id.try_into()?, local_message_id.try_into()?, text)
            .await?
            .into())
    }

    pub async fn submit_recording(
        &self,
        operation_id: String,
        recording: StagedAttachment,
    ) -> Result<MessageEnqueueReceipt, BridgeError> {
        Ok(self
            .session
            .submit_recording(operation_id.try_into()?, recording.try_into()?)
            .await?
            .into())
    }
}
