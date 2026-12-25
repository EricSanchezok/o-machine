// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Drafts belong to a pairing and recipient. Submission belongs to a session.
use super::{RoamieRuntime, RuntimeError, RuntimeResult, SessionHandle, selection::Selection};
use crate::{
    contract::{
        attachments::HistoryAttachment,
        delivery::MessageEnqueueReceipt,
        identifiers::{ChannelEventId, LocalMessageId},
    },
    storage::{Composition, Pairing, StagedAttachment},
};
use proto::BotId;

impl Selection {
    fn editor_pairing(&self, instance: &str, bot: Option<&BotId>) -> RuntimeResult<&Pairing> {
        let pairing = self.authenticated_pairing(instance)?;
        if bot.is_some() && !pairing.profile().planes.control {
            return Err(RuntimeError::PermissionDenied);
        }
        Ok(pairing)
    }
}

impl RoamieRuntime {
    pub async fn open_composition(
        &self,
        instance: String,
        bot: Option<BotId>,
    ) -> RuntimeResult<Composition> {
        self.call(move |worker| {
            let pairing = worker.selection.editor_pairing(&instance, bot.as_ref())?;
            Ok(worker
                .resources
                .store
                .open_composition(pairing, bot.as_ref())?)
        })
        .await
    }

    pub async fn save_composition(
        &self,
        instance: String,
        bot: Option<BotId>,
        expected: LocalMessageId,
        text: String,
        reply_to: Option<ChannelEventId>,
    ) -> RuntimeResult<LocalMessageId> {
        self.call(move |worker| {
            let pairing = worker.selection.editor_pairing(&instance, bot.as_ref())?;
            Ok(worker.resources.store.save_composition(
                pairing,
                bot.as_ref(),
                expected,
                text,
                reply_to,
            )?)
        })
        .await
    }
}

impl SessionHandle {
    pub async fn enqueue_composition(
        &self,
        revision: LocalMessageId,
        media: Vec<StagedAttachment>,
        references: Vec<HistoryAttachment>,
    ) -> RuntimeResult<MessageEnqueueReceipt> {
        self.call(move |session, resources| {
            if (!media.is_empty() || !references.is_empty())
                && !session.pairing.profile().planes.control
            {
                return Err(RuntimeError::PermissionDenied);
            }
            session.admit_outbox(|stored, _| {
                Ok(resources
                    .store
                    .enqueue_composition(stored, revision, &media, &references)?)
            })
        })
        .await
    }
}
