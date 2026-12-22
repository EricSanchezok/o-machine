// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Serialize pure transitions before releasing receipts, frames or voice effects.
//! A failed write invalidates the private working copy. Reload from the last durable
//! checkpoint instead of cloning an unbounded transcript for every callback.

use proto::event::Event;
use rusqlite::{Connection, OptionalExtension, params};

use super::{
    LocalStore, Pairing, StagedAttachment, StagedAttachmentMetadata, StorageError, StorageResult,
    codec::{event_id, event_key},
    history_repo::{history_window, local_echoes, save_message, save_page},
    outbox_repo::{self, Queue},
};

use crate::{
    ChatSession, RoamieError,
    contract::{
        connection::SessionEnvironment,
        delivery::ChannelRecovery,
        identifiers::{ChannelEventId, LocalMessageId},
        machine::SessionId,
    },
};

/// Read-only projection plus the last committed queue. Mutate through the storage owner.
pub struct StoredSession {
    chat: Option<ChatSession>,
    pub(super) pairing: Pairing,
    revision: i64,
    queue: Queue,
    staged_metadata: Vec<StagedAttachmentMetadata>,
}

impl StoredSession {
    pub fn chat(&self) -> StorageResult<&ChatSession> {
        self.chat.as_ref().ok_or(StorageError::ReloadRequired)
    }

    pub(crate) fn staged_metadata(&self) -> &[StagedAttachmentMetadata] {
        &self.staged_metadata
    }

    /// Publish the same committed change to both queue projections. A rollback
    /// leaves all previous labels intact and never exposes an uncommitted file.
    fn publish_queue(&mut self, next: Queue, added: &[StagedAttachment]) {
        self.staged_metadata
            .retain(|file| file.still_pending(&next));
        self.staged_metadata
            .extend(added.iter().map(StagedAttachmentMetadata::from));
        self.queue = next;
    }

    fn advance_checkpoint(
        &self,
        connection: &Connection,
        previous: Option<ChannelEventId>,
        next: Option<ChannelEventId>,
    ) -> StorageResult<i64> {
        let revision = self
            .revision
            .checked_add(1)
            .ok_or(RoamieError::CounterExhausted)?;
        let matched = connection.execute(
            "UPDATE pairings SET revision=?1, cursor=?2
             WHERE pairing_id=?3 AND revision=?4 AND cursor IS ?5
               AND NOT EXISTS (SELECT 1 FROM pairing_denials WHERE pairing_id=?3)",
            params![
                revision,
                next.map(event_key),
                self.pairing.id,
                self.revision,
                previous.map(event_key)
            ],
        )?;
        if matched == 0 {
            return Err(StorageError::ReloadRequired);
        }
        Ok(revision)
    }
}

fn queue_snapshot(chat: &ChatSession) -> Queue {
    chat.outbox_entries()
        .map(|entry| (entry.message.local_message_id, entry.clone()))
        .collect()
}

impl LocalStore {
    /// Recover under a fresh generation. Read the queue, cursor and visible rows from one snapshot.
    pub fn restore_session(
        &mut self,
        pairing: &Pairing,
        session_id: &SessionId,
        environment: SessionEnvironment,
        window: usize,
    ) -> StorageResult<StoredSession> {
        if pairing.channel() != &session_id.channel {
            return Err(RoamieError::ChannelMismatch.into());
        }
        let transaction = self.pairing_snapshot(pairing)?;
        let (revision, cursor): (i64, Option<[u8; 8]>) = transaction
            .query_row(
                "SELECT revision, cursor FROM pairings WHERE pairing_id=?1",
                [pairing.id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .ok_or(StorageError::PairingRemoved)?;
        let cursor = cursor.map(event_id).transpose()?;
        let (outbox, staged_metadata) = outbox_repo::load(&transaction, pairing)?;
        let state = ChannelRecovery {
            channel: pairing.channel().clone(),
            last_synchronized_event_id: cursor,
            outbox,
        };
        let mut chat = ChatSession::recover(state, session_id.clone(), environment)?;
        let page = history_window(&transaction, pairing, None, window)?;
        if page.messages.last().map(|message| message.event_id) != cursor {
            return Err(StorageError::Corrupt);
        }
        chat.hydrate_cached_history(page, session_id)?;
        chat.restore_local_echoes(local_echoes(&transaction, pairing, cursor)?)?;
        transaction.commit()?;
        let queue = queue_snapshot(&chat);
        Ok(StoredSession {
            chat: Some(chat),
            pairing: pairing.clone(),
            revision,
            queue,
            staged_metadata,
        })
    }

    /// Supply one pure domain transition. Do not perform I/O or publish its effects
    /// inside the closure. History advancement requires `commit_history_page`.
    pub fn transition<T>(
        &mut self,
        session: &mut StoredSession,
        apply: impl FnOnce(&mut ChatSession) -> crate::Result<T>,
    ) -> StorageResult<T> {
        self.transition_with_media(session, &[], apply)
    }

    /// Stage exactly the bytes referenced by the new intent in this transaction.
    pub fn transition_with_media<T>(
        &mut self,
        session: &mut StoredSession,
        media: &[StagedAttachment],
        apply: impl FnOnce(&mut ChatSession) -> crate::Result<T>,
    ) -> StorageResult<T> {
        self.commit_transition(session, media, None, apply)
    }

    pub(super) fn commit_transition<T>(
        &mut self,
        session: &mut StoredSession,
        media: &[StagedAttachment],
        submitted_revision: Option<LocalMessageId>,
        apply: impl FnOnce(&mut ChatSession) -> crate::Result<T>,
    ) -> StorageResult<T> {
        outbox_repo::validate_attachments(media)?;
        let mut chat = session.chat.take().ok_or(StorageError::ReloadRequired)?;
        let previous = chat.version().clone();
        let cursor = chat.history_progress().last_synchronized_event_id;
        let outcome = apply(&mut chat);
        if chat.version().session_id.channel != *session.pairing.channel()
            || chat.history_progress().last_synchronized_event_id != cursor
        {
            return Err(StorageError::ReloadRequired);
        }
        let output = match outcome {
            Ok(output) => output,
            Err(error) => {
                if chat.version() == &previous {
                    session.chat = Some(chat);
                }
                return Err(error.into());
            }
        };
        let conversation_changed = previous.session_id != chat.version().session_id
            || previous.projections.conversation != chat.version().projections.conversation;
        let queue_changed =
            conversation_changed && !chat.outbox_entries().eq(session.queue.values());
        if !media.is_empty() || queue_changed {
            let next = queue_snapshot(&chat);
            let transaction = self.write()?;
            let revision = session.advance_checkpoint(&transaction, cursor, cursor)?;
            if let Some(submitted) = submitted_revision {
                // A different writer may have edited the draft since it was read.
                // Consume it only in the transaction that admits its exact message.
                let retired = transaction.execute(
                    "DELETE FROM compositions WHERE pairing_id=?1 AND recipient='' AND local_id=?2",
                    params![session.pairing.id, submitted.get().to_be_bytes()],
                )?;
                if retired != 1 || !next.contains_key(&submitted) {
                    return Err(RoamieError::StaleOperation.into());
                }
            }
            outbox_repo::save_changes(
                &transaction,
                &session.pairing,
                &session.queue,
                &next,
                media,
            )?;
            // An Ack plus a live echo can retire a delivery before a synchronized page
            // exists. Keep that exact projection offline without skipping the intervening gap.
            for (id, previous_entry) in &session.queue {
                if let Some(echo) = chat.projected_echo(*id)
                    && Some(echo.event_id) > cursor
                    && previous_entry.observed_event_id != Some(echo.event_id)
                {
                    save_message(&transaction, &session.pairing, echo)?;
                }
            }
            transaction.commit()?;
            session.publish_queue(next, media);
            session.revision = revision;
        }
        session.chat = Some(chat);
        Ok(output)
    }

    /// Validate a requested page, commit projected rows and resulting queue changes
    /// against its original cursor, then publish the change to the in-memory session.
    pub fn commit_history_page(
        &mut self,
        session: &mut StoredSession,
        since: Option<ChannelEventId>,
        events: Vec<Event>,
        has_more: bool,
        session_id: &SessionId,
    ) -> StorageResult<()> {
        let page = session
            .chat()?
            .prepare_history_page(since, events, has_more, session_id)?;
        let transaction = self.write()?;
        let revision = session.advance_checkpoint(&transaction, since, page.next_cursor())?;
        save_page(&transaction, &session.pairing, &page)?;

        // Most pages have no pending deliveries. Copy the queue only for a matching echo.
        let mut updated_queue = None;
        for message in page.messages() {
            if let Some(id) = message.local_message_id
                && session.queue.contains_key(&id)
            {
                let next = updated_queue.get_or_insert_with(|| session.queue.clone());
                if next
                    .get_mut(&id)
                    .is_some_and(|entry| entry.record_echo(message.event_id))
                {
                    next.shift_remove(&id);
                }
            }
        }
        if let Some(next) = &updated_queue {
            outbox_repo::save_changes(&transaction, &session.pairing, &session.queue, next, &[])?;
        }
        transaction.commit()?;
        let mut chat = session.chat.take().ok_or(StorageError::ReloadRequired)?;
        chat.apply_committed_page(page)?;
        session.chat = Some(chat);
        if let Some(next) = updated_queue {
            session.publish_queue(next, &[]);
        }
        session.revision = revision;
        Ok(())
    }
}
