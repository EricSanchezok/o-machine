// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A confirmed delivery uses the original session and recipient. A share never
//! opens a timeline or mutates an editor. The editor path reserves its revision.

use super::{RuntimeError, RuntimeResult, SessionHandle, require_exact_bot_id};
use crate::{
    RoamieError,
    contract::{
        blob::{MessageAttachment, UploadedBlob},
        chat::MessageDraft,
        identifiers::LocalMessageId,
        machine::ChannelIdentity,
    },
    runtime::{
        MediaUpload,
        blob::{upload_verified, validate_blob_path},
    },
};
use proto::{BotId, Priority, control::BotTalkRequest};

/// Own the exact request across ambiguous responses, including attachment order and priority.
pub struct BotInstruction {
    channel: ChannelIdentity,
    request: BotTalkRequest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BotInstructionReceipt {
    Enqueued,
    AlreadyAccepted,
}

impl SessionHandle {
    /// Stage one verified attachment without opening a Signal subscription.
    pub async fn upload_bot_attachment(
        &self,
        attachment: MediaUpload,
    ) -> RuntimeResult<UploadedBlob> {
        let bytes = attachment.validated_size()?;
        let receipt = self
            .control_with_admission(
                move |_, _, resources| resources.upload_budget.reserve(bytes),
                move |client, permit| {
                    upload_verified(client, attachment, permit.clone(), |_, _| {})
                },
            )
            .await?;
        self.call(move |session, resources| Ok(receipt.cache_photo(resources, &session.pairing)))
            .await
    }

    /// Use the share's own identity and leave the recipient's editor untouched.
    pub async fn send_bot_share(
        &self,
        bot_id: &BotId,
        share_id: LocalMessageId,
        content: &MessageDraft,
    ) -> RuntimeResult<BotInstructionReceipt> {
        require_exact_bot_id(bot_id)?;
        MessageDraft::check_attachment_count(content.attachments.len())?;
        let instruction =
            self.prepare_bot_instruction(bot_id, content, Priority::Normal, share_id.get())?;
        self.deliver_bot_instruction(&instruction).await
    }

    /// Persist the immutable instruction before dispatch. A retry after restart
    /// reuses the same idempotency key, text and uploaded parts.
    pub async fn send_bot_composition(
        &self,
        bot_id: &BotId,
        revision: LocalMessageId,
        uploads: Vec<UploadedBlob>,
    ) -> RuntimeResult<BotInstructionReceipt> {
        require_exact_bot_id(bot_id)?;
        let bot = bot_id.clone();
        let mut draft = self
            .call(move |session, resources| {
                let environment = session.stored.chat()?.environment();
                environment.require_authenticated()?;
                if !environment.planes.control {
                    return Err(RuntimeError::PermissionDenied);
                }
                Ok(resources
                    .store
                    .open_composition(&session.pairing, Some(&bot))?)
            })
            .await?;
        if revision != draft.revision || (draft.awaiting_receipt && !uploads.is_empty()) {
            return Err(RoamieError::StaleOperation.into());
        }
        if !draft.awaiting_receipt {
            MessageDraft::check_attachment_count(uploads.len())?;
        }
        draft.content.attachments.extend(
            uploads
                .into_iter()
                .map(|blob| MessageAttachment::Uploaded { blob }),
        );
        let instruction =
            self.prepare_bot_instruction(bot_id, &draft.content, Priority::high(), revision.get())?;
        let bot = bot_id.clone();
        self.call(move |session, resources| {
            resources.store.reserve_instruction(
                &session.pairing,
                &bot,
                revision,
                &draft.content,
            )?;
            Ok(())
        })
        .await?;
        let receipt = self.deliver_bot_instruction(&instruction).await?;
        self.release_bot_composition(bot_id, revision).await?;
        Ok(receipt)
    }

    /// Discard only the local retry. This cannot recall a remote instruction.
    pub(super) async fn release_bot_composition(
        &self,
        bot_id: &BotId,
        revision: LocalMessageId,
    ) -> RuntimeResult<()> {
        let bot = bot_id.clone();
        self.call(move |session, resources| {
            resources
                .store
                .release_instruction(&session.pairing, &bot, revision)?;
            Ok(())
        })
        .await
    }

    pub(super) fn prepare_bot_instruction(
        &self,
        bot_id: &BotId,
        draft: &MessageDraft,
        priority: Priority,
        nonce: u128,
    ) -> RuntimeResult<BotInstruction> {
        draft.validate_submission()?;
        for attachment in &draft.attachments {
            if let MessageAttachment::Uploaded { blob } = attachment {
                validate_blob_path(&blob.blob_id)?;
            }
        }
        let parts = draft.resolved_parts()?;
        Ok(BotInstruction {
            channel: self.id().channel.clone(),
            request: BotTalkRequest {
                bot_id: bot_id.clone(),
                parts,
                priority,
                idempotency_key: Some(format!("roamie-bot-{nonce:032x}")),
            },
        })
    }

    pub(super) async fn deliver_bot_instruction(
        &self,
        instruction: &BotInstruction,
    ) -> RuntimeResult<BotInstructionReceipt> {
        self.control(|client| async move {
            let receipt = client.bots().talk(&instruction.request).await?;
            if receipt.bot_id != instruction.request.bot_id || !receipt.delivered {
                return Err(RuntimeError::Protocol);
            }
            Ok(if receipt.created {
                BotInstructionReceipt::Enqueued
            } else {
                BotInstructionReceipt::AlreadyAccepted
            })
        })
        .await
    }
}

impl BotInstruction {
    pub(super) fn targets(&self, channel: &ChannelIdentity, bot_id: &BotId) -> bool {
        &self.channel == channel && &self.request.bot_id == bot_id
    }
}
