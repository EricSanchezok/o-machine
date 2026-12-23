// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! An occurrence is identified by the source event and its original part
//! position. A blob can occur more than once, even in the same message.

use crate::RoamieError;
use proto::attachment::AttachmentCategory;
use rusqlite::{Connection, OptionalExtension, params};

use super::{
    LocalStore, Pairing, StorageError, StorageResult,
    codec::{decode, encode, event_id, event_key},
    history_repo::decode_message,
};
use crate::contract::{
    attachments::{
        AttachmentPage, AttachmentPosition, AttachmentQuery, HistoryAttachment,
        MessageAttachmentEntry,
    },
    blob::MessageAttachment,
    chat::{ChatMessage, ChatPart},
};

const BACKFILL_BATCH: u32 = 64;

/// Always runs inside the transaction that owns the message or the legacy
/// batch checkpoint. A text-only message takes no space in the index.
pub(super) fn index_attachments(
    connection: &Connection,
    pairing: &Pairing,
    message: &ChatMessage,
) -> StorageResult<()> {
    if !message
        .parts
        .iter()
        .any(|part| matches!(part, ChatPart::Blob { .. }))
    {
        return Ok(());
    }
    let key = event_key(message.event_id);
    let mut text = String::new();
    for part in &message.parts {
        if let ChatPart::Text { text: body } = part {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&body.to_lowercase());
        }
    }
    // New live rows may already be indexed when the legacy scan reaches them.
    let inserted = connection.execute(
        "INSERT INTO attachment_sources(pairing_id,event_id,created_at_ms,search_text)
         VALUES(?1,?2,?3,?4) ON CONFLICT(pairing_id,event_id) DO NOTHING",
        params![pairing.id, key, message.created_at_ms, text],
    )?;
    if inserted == 0 {
        return Ok(());
    }
    let mut statement = connection.prepare(
        "INSERT INTO message_attachments(pairing_id,event_id,part_index,category,search_name,metadata)
         VALUES(?1,?2,?3,?4,?5,?6)",
    )?;
    for (index, part) in message.parts.iter().enumerate() {
        let ChatPart::Blob { blob } = part else {
            continue;
        };
        let position = u32::try_from(index).map_err(|_| StorageError::Corrupt)?;
        let category = AttachmentCategory::from_mime(&blob.mime);
        let name = blob.name.as_deref().unwrap_or_default().to_lowercase();
        statement.execute(params![
            pairing.id,
            key,
            position,
            category.as_str(),
            name,
            encode(blob)?
        ])?;
    }
    Ok(())
}

/// A pending result asks the runtime to yield to other session work before
/// continuing. A ready result is complete up to its exclusive next position.
pub enum AttachmentRead {
    Indexing,
    Ready(AttachmentPage),
}

impl LocalStore {
    /// One bounded step. Only selected, synchronized channel messages are
    /// eligible. No blob store, network connection or live history is touched.
    pub fn read_attachments(
        &mut self,
        pairing: &Pairing,
        query: &AttachmentQuery,
        limit: usize,
    ) -> StorageResult<AttachmentRead> {
        if !(1..=100).contains(&limit) || query.search.chars().count() > 256 {
            return Err(StorageError::InvalidWindow);
        }
        let has_legacy = self
            .connection
            .prepare("SELECT 1 FROM attachment_backfill WHERE pairing_id=?1")?
            .exists([pairing.id])?;
        if has_legacy {
            self.index_older_messages(pairing)?;
        }
        let snapshot = self.pairing_snapshot(pairing)?;
        let through = backfill_boundary(&snapshot, pairing)?;
        let category = query.category.map(AttachmentCategory::as_str);
        let search = query.search.trim().to_lowercase();
        // An uncommon query should scan the index once, not once per batch.
        if through.is_some() && (!search.is_empty() || category.is_some()) {
            return Ok(AttachmentRead::Indexing);
        }
        let (upper, part) = query
            .after
            .map_or((u64::MAX.to_be_bytes(), -1), |position| {
                (event_key(position.event_id), i64::from(position.part_index))
            });
        // Only constant SQL fragments are composed here. Separate query
        // shapes let SQLite seek by category without scanning other types.
        let filter = if category.is_some() {
            "a.category=?5"
        } else {
            "?5 IS NULL"
        };
        let mut statement = snapshot.prepare(&format!(
            "SELECT a.event_id,a.part_index,s.created_at_ms,a.metadata
             FROM message_attachments a
             JOIN attachment_sources s USING(pairing_id,event_id)
             JOIN pairings p USING(pairing_id)
             WHERE a.pairing_id=?1 AND a.event_id<=p.cursor AND a.event_id>?2
               AND a.event_id<=?3 AND (a.event_id<?3 OR a.part_index>?4)
               AND {filter}
               AND (?6='' OR instr(a.search_name,?6)>0 OR instr(s.search_text,?6)>0)
             ORDER BY a.event_id DESC,a.part_index ASC LIMIT ?7",
        ))?;
        let mut rows = statement.query(params![
            pairing.id,
            through.unwrap_or_default(),
            upper,
            part,
            category,
            search,
            u32::try_from(limit + 1).map_err(|_| StorageError::InvalidWindow)?
        ])?;
        let mut items = Vec::with_capacity(limit);
        while items.len() < limit
            && let Some(row) = rows.next()?
        {
            items.push(MessageAttachmentEntry {
                position: AttachmentPosition {
                    event_id: event_id(row.get(0)?)?,
                    part_index: row.get(1)?,
                },
                created_at_ms: row.get(2)?,
                blob: decode(&row.get::<_, String>(3)?)?,
            });
        }
        let next = if rows.next()?.is_some() {
            items.last().map(|item| item.position)
        } else if through.is_some() {
            return Ok(AttachmentRead::Indexing);
        } else {
            None
        };
        Ok(AttachmentRead::Ready(AttachmentPage { items, next }))
    }

    fn index_older_messages(&mut self, pairing: &Pairing) -> StorageResult<()> {
        let transaction = self.write()?;
        pairing.require_current(&transaction)?;
        let Some(through) = backfill_boundary(&transaction, pairing)? else {
            return Ok(());
        };
        let mut remaining = None;
        {
            let mut statement = transaction.prepare(
                "SELECT event_id,local_id,projection FROM history
                 WHERE pairing_id=?1 AND event_id<=?2 ORDER BY event_id DESC LIMIT ?3",
            )?;
            let mut rows = statement.query(params![pairing.id, through, BACKFILL_BATCH + 1])?;
            for _ in 0..BACKFILL_BATCH {
                let Some(row) = rows.next()? else {
                    break;
                };
                let message = decode_message(row)?;
                index_attachments(&transaction, pairing, &message)?;
            }
            if let Some(row) = rows.next()? {
                remaining = Some(row.get::<_, [u8; 8]>(0)?);
            }
        }
        if let Some(next) = remaining {
            transaction.execute(
                "UPDATE attachment_backfill SET through=?2 WHERE pairing_id=?1",
                params![pairing.id, next],
            )?;
        } else {
            transaction.execute(
                "DELETE FROM attachment_backfill WHERE pairing_id=?1",
                [pairing.id],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }
}

fn backfill_boundary(connection: &Connection, pairing: &Pairing) -> StorageResult<Option<[u8; 8]>> {
    Ok(connection
        .query_row(
            "SELECT through FROM attachment_backfill WHERE pairing_id=?1",
            [pairing.id],
            |row| row.get(0),
        )
        .optional()?)
}

/// Resolve every occurrence against its source message in the same snapshot
/// as the editor revision. Neither filenames nor blob authority come from JS.
pub(super) fn insert_history_attachments(
    snapshot: &Connection,
    pairing: &Pairing,
    parts: &mut Vec<MessageAttachment>,
    reused: &[HistoryAttachment],
) -> StorageResult<()> {
    if reused.is_empty() {
        return Ok(());
    }
    let mut select = snapshot.prepare(
        "SELECT event_id,local_id,projection FROM history JOIN pairings USING(pairing_id)
         WHERE pairing_id=?1 AND event_id=?2 AND event_id<=cursor",
    )?;
    let mut previous = None;
    for reference in reused {
        let index = reference.draft_index as usize;
        if index > parts.len() || previous.is_some_and(|last| last >= index) {
            return Err(RoamieError::InvalidAttachment.into());
        }
        let position = reference.position;
        let mut rows = select.query(params![pairing.id, event_key(position.event_id)])?;
        let message = decode_message(rows.next()?.ok_or(RoamieError::InvalidAttachment)?)?;
        let Some(ChatPart::Blob { blob }) = message.parts.get(position.part_index as usize) else {
            return Err(RoamieError::InvalidAttachment.into());
        };
        if blob.blob_id != reference.blob_id {
            return Err(RoamieError::InvalidAttachment.into());
        }
        parts.insert(index, MessageAttachment::Uploaded { blob: blob.clone() });
        previous = Some(index);
    }
    Ok(())
}
