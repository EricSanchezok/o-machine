// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Ordered durable projections. A live echo may precede its synchronized page.

use super::{
    LocalStore, Pairing, StorageError, StorageResult,
    codec::{decode, encode, event_key},
};
use crate::{
    RoamieError,
    contract::{
        chat::ChatMessage,
        history::{CachedHistoryPage, PreparedHistoryPage},
        identifiers::ChannelEventId,
    },
};
use rusqlite::{Connection, Row, params};

pub(super) fn decode_message(row: &Row<'_>) -> StorageResult<ChatMessage> {
    let message: ChatMessage = decode(&row.get::<_, String>(2)?)?;
    if event_key(message.event_id) != row.get::<_, [u8; 8]>(0)?
        || message.local_message_id.map(|id| id.get().to_be_bytes())
            != row.get::<_, Option<[u8; 16]>>(1)?
    {
        return Err(StorageError::Corrupt);
    }
    Ok(message)
}

pub(super) fn save_message(
    connection: &Connection,
    pairing: &Pairing,
    message: &ChatMessage,
) -> StorageResult<()> {
    // Our outgoing echo may be durable before catch-up reaches it. It must match exactly.
    let written = connection.execute(
        "INSERT INTO history(pairing_id, event_id, local_id, projection) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(pairing_id,event_id) DO NOTHING",
        params![
            pairing.id,
            event_key(message.event_id),
            message.local_message_id.map(|id| id.get().to_be_bytes()),
            encode(message)?
        ],
    )?;
    if written == 0 {
        let mut query = connection.prepare(
            "SELECT event_id, local_id, projection FROM history WHERE pairing_id=?1 AND event_id=?2",
        )?;
        let mut rows = query.query(params![pairing.id, event_key(message.event_id)])?;
        if &decode_message(rows.next()?.ok_or(StorageError::Corrupt)?)? != message {
            return Err(StorageError::Corrupt);
        }
    } else {
        super::attachment_repo::index_attachments(connection, pairing, message)?;
    }
    Ok(())
}

pub(super) fn history_window(
    connection: &Connection,
    pairing: &Pairing,
    before: Option<ChannelEventId>,
    limit: usize,
) -> StorageResult<CachedHistoryPage> {
    if !(1..=1000).contains(&limit) {
        return Err(StorageError::InvalidWindow);
    }
    let mut statement = connection.prepare(
        "SELECT event_id, local_id, projection FROM history JOIN pairings USING(pairing_id)
         WHERE pairing_id=?1 AND event_id<=cursor AND event_id<=?2
         ORDER BY event_id DESC LIMIT ?3",
    )?;
    // Bind a concrete upper bound so SQLite can seek directly into the composite primary key.
    let upper = before.map_or(u64::MAX, |id| id.get() - 1);
    let mut rows = statement.query(params![
        pairing.id,
        upper.to_be_bytes(),
        u32::try_from(limit + 1).map_err(|_| StorageError::InvalidWindow)?
    ])?;
    let mut messages = Vec::new();
    while messages.len() < limit
        && let Some(row) = rows.next()?
    {
        messages.push(decode_message(row)?);
    }
    // Probe a single indexed row. Never decode a body outside the requested page.
    let has_earlier = messages.len() == limit && rows.next()?.is_some();
    messages.reverse();
    Ok(CachedHistoryPage {
        channel: pairing.channel().clone(),
        before,
        has_earlier,
        messages,
    })
}

pub(super) fn local_echoes(
    connection: &Connection,
    pairing: &Pairing,
    cursor: Option<ChannelEventId>,
) -> StorageResult<Vec<ChatMessage>> {
    let mut statement = connection.prepare(
        "SELECT event_id, local_id, projection FROM history WHERE pairing_id=?1 AND event_id>?2 ORDER BY event_id",
    )?;
    let mut rows = statement.query(params![pairing.id, cursor.map_or([0; 8], event_key)])?;
    let mut echoes = Vec::new();
    while let Some(row) = rows.next()? {
        echoes.push(decode_message(row)?);
    }
    Ok(echoes)
}

impl LocalStore {
    pub(crate) fn stored_message(
        &self,
        pairing: &Pairing,
        id: ChannelEventId,
    ) -> StorageResult<Option<ChatMessage>> {
        let snapshot = self.pairing_snapshot(pairing)?;
        let mut query = snapshot.prepare(
            "SELECT event_id, local_id, projection FROM history WHERE pairing_id=?1 AND event_id=?2",
        )?;
        let mut rows = query.query(params![pairing.id, event_key(id)])?;
        rows.next()?.map(decode_message).transpose()
    }

    /// Ascending committed rows. The upper boundary is exclusive.
    pub fn history(
        &self,
        pairing: &Pairing,
        before: Option<ChannelEventId>,
        limit: usize,
    ) -> StorageResult<CachedHistoryPage> {
        let snapshot = self.pairing_snapshot(pairing)?;
        history_window(&snapshot, pairing, before, limit)
    }
}

pub(super) fn save_page(
    connection: &Connection,
    pairing: &Pairing,
    page: &PreparedHistoryPage,
) -> StorageResult<()> {
    for message in page.messages() {
        save_message(connection, pairing, message)?;
    }
    // A page cannot pass a previously observed local echo without including it.
    // Channel IDs themselves need not be consecutive.
    let covered: i64 = connection.query_row(
        "SELECT count(*) FROM history WHERE pairing_id=?1 AND event_id>?2 AND event_id<=?3",
        params![
            pairing.id,
            page.previous_cursor().map_or([0; 8], event_key),
            page.next_cursor().map(event_key)
        ],
        |row| row.get(0),
    )?;
    if usize::try_from(covered).ok() != Some(page.messages().len()) {
        return Err(RoamieError::InvalidHistoryPage.into());
    }
    Ok(())
}
