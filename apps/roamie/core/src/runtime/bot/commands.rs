// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Control receipts acknowledge the request. Signal and history describe what ran.
//! Only a prepared instruction has a replay key. Never automatically replay mutations.

use super::{
    BotInstruction, BotInstructionReceipt, BotThread, RuntimeError, RuntimeResult, SessionHandle,
};
use crate::{
    RoamieError,
    contract::{
        blob::UploadedBlob, bot::BotActivity, chat::MessageDraft, identifiers::LocalMessageId,
    },
    runtime::{MediaUpload, control::RequestClass},
    storage::StorageError,
};
use proto::{
    BotId, Priority,
    control::BotSpawnRequest,
    store::{BotCursor, BotPatch, BotQuery, BotRecord, BotSummary},
};

pub struct BotDirectoryPage {
    pub items: Vec<BotActivity>,
    pub next_cursor: Option<BotCursor>,
}

pub(super) fn checked_activity(expected: &BotId, record: &BotRecord) -> RuntimeResult<BotActivity> {
    if &record.id != expected {
        return Err(RuntimeError::Protocol);
    }
    Ok(BotActivity::from(&BotSummary::from(record)))
}

impl SessionHandle {
    /// The directory can include archived Bots and specialists outside the live roster.
    pub async fn query_bots(&self, query: BotQuery) -> RuntimeResult<BotDirectoryPage> {
        if !(1..=200).contains(&query.limit) {
            return Err(StorageError::InvalidWindow.into());
        }
        self.control(move |client| async move {
            let page = client.bots().query(&query).await?;
            let mut previous = query
                .cursor
                .as_ref()
                .map(|cursor| (cursor.updated_at, &cursor.id));
            if page.items.len() > query.limit {
                return Err(RuntimeError::Protocol);
            }
            for item in &page.items {
                let key = (item.updated_at, &item.id);
                if previous.is_some_and(|before| key >= before) {
                    return Err(RuntimeError::Protocol);
                }
                previous = Some(key);
            }
            if let Some(cursor) = &page.next_cursor
                && (page.items.is_empty() || previous != Some((cursor.updated_at, &cursor.id)))
            {
                return Err(RuntimeError::Protocol);
            }
            Ok(BotDirectoryPage {
                items: page.items.iter().map(BotActivity::from).collect(),
                next_cursor: page.next_cursor,
            })
        })
        .await
    }

    /// Create an idle specialist with the gateway defaults. Send initial work separately.
    pub async fn spawn_bot(&self, name: String, role: String) -> RuntimeResult<BotActivity> {
        let request = BotSpawnRequest::new(name, role);
        self.control(move |client| async move {
            let record = client.bots().spawn(&request).await?;
            Ok(BotActivity::from(&BotSummary::from(&record)))
        })
        .await
    }
}

impl BotThread {
    /// Upload directly to the focused Bot. Retain the source until the verified receipt arrives.
    /// A saturated upload budget returns `AtCapacity` without reading a deferred source.
    pub async fn upload_attachment(&self, attachment: MediaUpload) -> RuntimeResult<UploadedBlob> {
        self.while_focused(self.session.upload_bot_attachment(attachment))
            .await
    }

    /// Prepare once per user action. A new instruction always gets a new identity,
    /// even when two consecutive messages contain exactly the same text.
    pub fn prepare_instruction(
        &self,
        draft: &MessageDraft,
        priority: Priority,
    ) -> RuntimeResult<BotInstruction> {
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).map_err(|_| RuntimeError::RuntimeUnavailable)?;
        self.require_focus()?;
        MessageDraft::check_attachment_count(draft.attachments.len())?;
        self.session.prepare_bot_instruction(
            &self.bot_id,
            draft,
            priority,
            u128::from_be_bytes(bytes),
        )
    }

    /// Reuse an instruction only on its original machine, source and Bot.
    pub async fn send_instruction(
        &self,
        instruction: &BotInstruction,
    ) -> RuntimeResult<BotInstructionReceipt> {
        if !instruction.targets(&self.session.id().channel, &self.bot_id) {
            return Err(RoamieError::StaleOperation.into());
        }
        self.while_focused(self.session.deliver_bot_instruction(instruction))
            .await
    }

    /// A submission through a view handle remains scoped to that opening.
    pub async fn send_composition(
        &self,
        revision: LocalMessageId,
        uploads: Vec<UploadedBlob>,
    ) -> RuntimeResult<BotInstructionReceipt> {
        self.while_focused(
            self.session
                .send_bot_composition(&self.bot_id, revision, uploads),
        )
        .await
    }

    /// Discard only the local retry. This cannot recall a remote instruction.
    pub async fn release_composition(&self, revision: LocalMessageId) -> RuntimeResult<()> {
        self.while_focused(self.session.release_bot_composition(&self.bot_id, revision))
            .await
    }

    pub async fn rename(&self, name: String) -> RuntimeResult<BotActivity> {
        let patch = BotPatch {
            name: Some(name),
            ..BotPatch::default()
        };
        self.control(RequestClass::Interactive, |client| async move {
            let record = client.bots().patch(&self.bot_id, &patch).await?;
            checked_activity(&self.bot_id, &record)
        })
        .await
    }

    /// The server targets the Bot's active work at dispatch. A later instruction can wake it.
    pub async fn stop(&self) -> RuntimeResult<bool> {
        self.control(RequestClass::Cancellation, |client| async move {
            Ok(client.bots().stop(&self.bot_id).await?)
        })
        .await
    }

    /// Permanent archival requires a separate, explicit user action.
    pub async fn close_permanently(&self) -> RuntimeResult<BotActivity> {
        self.control(RequestClass::Interactive, |client| async move {
            let record = client.bots().close(&self.bot_id).await?;
            if !record.status.is_closed() {
                return Err(RuntimeError::Protocol);
            }
            checked_activity(&self.bot_id, &record)
        })
        .await
    }
}
