// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Editor operations are serialized with the rest of the selected session.
use super::{RuntimeError, RuntimeResult, SessionHandle};
use crate::{
    contract::{
        delivery::MessageEnqueueReceipt,
        identifiers::{ChannelEventId, LocalMessageId},
    },
    storage::{Composition, StagedAttachment},
};
use proto::BotId;

impl SessionHandle {
    pub async fn open_composition(&self, bot: Option<BotId>) -> RuntimeResult<Composition> {
        self.call(move |session, resources| {
            if bot.is_some() && !session.pairing.profile().planes.control {
                return Err(RuntimeError::PermissionDenied);
            }
            Ok(resources
                .store
                .open_composition(&session.pairing, bot.as_ref())?)
        })
        .await
    }

    pub async fn save_composition(
        &self,
        bot: Option<BotId>,
        expected: LocalMessageId,
        text: String,
        reply_to: Option<ChannelEventId>,
    ) -> RuntimeResult<LocalMessageId> {
        self.call(move |session, resources| {
            if bot.is_some() && !session.pairing.profile().planes.control {
                return Err(RuntimeError::PermissionDenied);
            }
            Ok(resources.store.save_composition(
                &session.pairing,
                bot.as_ref(),
                expected,
                text,
                reply_to,
            )?)
        })
        .await
    }

    pub async fn enqueue_composition(
        &self,
        revision: LocalMessageId,
        media: Vec<StagedAttachment>,
    ) -> RuntimeResult<MessageEnqueueReceipt> {
        self.call(move |session, resources| {
            if !media.is_empty() && !session.pairing.profile().planes.control {
                return Err(RuntimeError::PermissionDenied);
            }
            Ok(resources
                .store
                .enqueue_composition(&mut session.stored, revision, &media)?)
        })
        .await
    }
}
