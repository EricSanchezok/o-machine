// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Only changes to pending deliveries touch the queue. Never rewrite attachment
//! bytes on retries, session changes or a history refresh.

use indexmap::IndexMap;
use rusqlite::{Connection, params};
use std::collections::{BTreeMap, BTreeSet};

use super::{
    LocalStore, Pairing, StorageError, StorageResult,
    codec::{decode, encode, event_id, event_key},
    validate_media,
};
use crate::{
    RoamieError,
    contract::{
        blob::MessageAttachment,
        delivery::OutboxEntry,
        identifiers::{LocalAttachmentId, LocalMessageId},
    },
};

pub(super) type Queue = IndexMap<LocalMessageId, OutboxEntry>;

/// Media is owned by one pending message. IDs need only be unique within that message.
pub struct StagedAttachment {
    pub local_message_id: LocalMessageId,
    pub attachment_id: LocalAttachmentId,
    pub mime: String,
    pub name: Option<String>,
    pub content: Vec<u8>,
}

/// The in-memory outbox keeps labels and sizes only. Its key includes the
/// message because attachment IDs may repeat in other queued messages.
#[derive(Clone)]
pub struct StagedAttachmentMetadata {
    pub local_message_id: LocalMessageId,
    pub attachment_id: LocalAttachmentId,
    pub mime: String,
    pub name: Option<String>,
    pub size_bytes: usize,
}

impl From<&StagedAttachment> for StagedAttachmentMetadata {
    fn from(file: &StagedAttachment) -> Self {
        Self {
            local_message_id: file.local_message_id,
            attachment_id: file.attachment_id,
            mime: file.mime.clone(),
            name: file.name.clone(),
            size_bytes: file.content.len(),
        }
    }
}

impl StagedAttachmentMetadata {
    pub(super) fn still_pending(&self, queue: &Queue) -> bool {
        queue
            .get(&self.local_message_id)
            .is_some_and(|entry| staged_ids(entry).any(|id| id == self.attachment_id))
    }
}

/// Validate supplied bytes without touching session state. Membership in the
/// newly queued intents can only be established inside the write transaction.
pub(super) fn validate_attachments(attachments: &[StagedAttachment]) -> StorageResult<()> {
    let mut seen = BTreeSet::new();
    for attachment in attachments {
        validate_media(&attachment.mime, attachment.content.len())?;
        if !seen.insert((attachment.local_message_id, attachment.attachment_id)) {
            return Err(RoamieError::InvalidAttachment.into());
        }
    }
    Ok(())
}

impl LocalStore {
    /// Load one upload on demand. Recovery reads metadata only.
    pub fn staged_attachment(
        &self,
        pairing: &Pairing,
        local_message_id: LocalMessageId,
        attachment_id: LocalAttachmentId,
    ) -> StorageResult<Option<StagedAttachment>> {
        self.load_staged_with_budget(
            pairing,
            local_message_id,
            attachment_id,
            proto::DEFAULT_MAX_BLOB_UPLOAD_BYTES,
        )
    }

    /// SQLite can inspect the BLOB length without materializing a deferred body.
    pub(crate) fn load_staged_with_budget(
        &self,
        pairing: &Pairing,
        local_message_id: LocalMessageId,
        attachment_id: LocalAttachmentId,
        budget: usize,
    ) -> StorageResult<Option<StagedAttachment>> {
        let snapshot = self.pairing_snapshot(pairing)?;
        let mut query = snapshot.prepare(
            "SELECT mime, name, CASE WHEN length(content) <= ?4 THEN content END
             FROM staged_attachments WHERE pairing_id=?1 AND local_id=?2 AND attachment_id=?3",
        )?;
        let mut rows = query.query(params![
            pairing.id,
            local_message_id.get().to_be_bytes(),
            attachment_id.get().to_be_bytes(),
            i64::try_from(budget).map_err(|_| StorageError::MediaTooLarge)?
        ])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        Ok(Some(StagedAttachment {
            local_message_id,
            attachment_id,
            mime: row.get(0)?,
            name: row.get(1)?,
            content: row
                .get::<_, Option<Vec<u8>>>(2)?
                .ok_or(StorageError::MediaTooLarge)?,
        }))
    }
}

fn staged_ids(entry: &OutboxEntry) -> impl Iterator<Item = LocalAttachmentId> + '_ {
    entry
        .message
        .content
        .attachments
        .iter()
        .filter_map(|attachment| match attachment {
            MessageAttachment::Staged { attachment_id } => Some(*attachment_id),
            MessageAttachment::Uploaded { .. } => None,
        })
}

pub(super) fn load(
    connection: &Connection,
    pairing: &Pairing,
) -> StorageResult<(Vec<OutboxEntry>, Vec<StagedAttachmentMetadata>)> {
    let mut statement = connection.prepare(
        "SELECT local_id, intent, delivery, attempts, observed_id, history.event_id
         FROM outbox LEFT JOIN history USING(pairing_id, local_id)
         WHERE pairing_id=?1 ORDER BY sequence",
    )?;
    let mut rows = statement.query([pairing.id])?;
    let mut queue = Vec::new();
    let mut expected = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let entry = OutboxEntry {
            message: decode(&row.get::<_, String>(1)?)?,
            delivery: decode(&row.get::<_, String>(2)?)?,
            attempts: row.get(3)?,
            observed_event_id: row
                .get::<_, Option<[u8; 8]>>(4)?
                .map(event_id)
                .transpose()?,
        };
        let key = entry.message.local_message_id.get().to_be_bytes();
        if key != row.get::<_, [u8; 16]>(0)?
            || entry.observed_event_id.map(event_key) != row.get::<_, Option<[u8; 8]>>(5)?
        {
            return Err(StorageError::Corrupt);
        }
        for id in staged_ids(&entry) {
            expected.insert(
                (key, id.get().to_be_bytes()),
                (entry.message.local_message_id, id),
            );
        }
        queue.push(entry);
    }
    let mut files = Vec::with_capacity(expected.len());
    let mut staged = connection.prepare(
        "SELECT local_id, attachment_id, mime, name, length(content)
         FROM staged_attachments WHERE pairing_id=?1",
    )?;
    let mut rows = staged.query([pairing.id])?;
    while let Some(row) = rows.next()? {
        let (local_message_id, attachment_id) = expected
            .remove(&(row.get(0)?, row.get(1)?))
            .ok_or(StorageError::Corrupt)?;
        files.push(StagedAttachmentMetadata {
            local_message_id,
            attachment_id,
            mime: row.get(2)?,
            name: row.get(3)?,
            size_bytes: usize::try_from(row.get::<_, i64>(4)?)
                .map_err(|_| StorageError::Corrupt)?,
        });
    }
    if !expected.is_empty() {
        return Err(StorageError::Corrupt);
    }
    Ok((queue, files))
}

pub(super) fn save_changes(
    connection: &Connection,
    pairing: &Pairing,
    previous: &Queue,
    next: &Queue,
    attachments: &[StagedAttachment],
) -> StorageResult<()> {
    for id in previous.keys().filter(|id| !next.contains_key(*id)) {
        // This also releases any remaining staged content on an explicit local discard.
        connection.execute(
            "DELETE FROM outbox WHERE pairing_id=?1 AND local_id=?2",
            params![pairing.id, id.get().to_be_bytes()],
        )?;
    }
    let mut required = BTreeSet::new();
    for (id, entry) in next {
        let old = previous.get(id);
        if old == Some(entry) {
            continue;
        }
        let key = id.get().to_be_bytes();
        if let Some(old) = old {
            for resolved in
                staged_ids(old).filter(|old_id| !staged_ids(entry).any(|id| id == *old_id))
            {
                connection.execute(
                    "DELETE FROM staged_attachments WHERE pairing_id=?1 AND local_id=?2 AND attachment_id=?3",
                    params![pairing.id, key, resolved.get().to_be_bytes()],
                )?;
            }
        } else {
            // A narrow history window does not protect against reusing an evicted key.
            if connection
                .prepare("SELECT 1 FROM history WHERE pairing_id=?1 AND local_id=?2")?
                .exists(params![pairing.id, key])?
            {
                return Err(RoamieError::DuplicateMessage.into());
            }
            required.extend(staged_ids(entry).map(|attachment| (*id, attachment)));
        }
        connection.execute(
            "INSERT INTO outbox(pairing_id, local_id, intent, delivery, attempts, observed_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(pairing_id, local_id) DO UPDATE SET intent=excluded.intent,
                delivery=excluded.delivery, attempts=excluded.attempts, observed_id=excluded.observed_id",
            params![pairing.id, key, encode(&entry.message)?, encode(&entry.delivery)?,
                entry.attempts, entry.observed_event_id.map(event_key)],
        )?;
    }
    for attachment in attachments {
        if !required.remove(&(attachment.local_message_id, attachment.attachment_id)) {
            return Err(RoamieError::InvalidAttachment.into());
        }
        connection.execute(
            "INSERT INTO staged_attachments(pairing_id, local_id, attachment_id, mime, name, content)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![pairing.id, attachment.local_message_id.get().to_be_bytes(),
                attachment.attachment_id.get().to_be_bytes(), attachment.mime, attachment.name, attachment.content],
        )?;
    }
    if !required.is_empty() {
        return Err(RoamieError::InvalidAttachment.into());
    }
    Ok(())
}
