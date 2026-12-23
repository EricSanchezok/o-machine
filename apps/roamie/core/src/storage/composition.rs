// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One editable composition per pairing and recipient. Each revision has its own
//! submission key. Only an ambiguous Bot instruction survives as a locked draft.

use super::{
    LocalStore, Pairing, StagedAttachment, StorageError, StorageResult, StoredSession,
    codec::{decode, encode, event_id, event_key, random_id},
};
use crate::{
    RoamieError,
    contract::{
        attachments::HistoryAttachment,
        blob::MessageAttachment,
        chat::{MessageDraft, MessageReference, SendMessageInput},
        delivery::MessageEnqueueReceipt,
        identifiers::{ChannelEventId, LocalMessageId},
    },
};
use proto::BotId;
use rusqlite::{Connection, OptionalExtension, params};

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Composition {
    pub revision: LocalMessageId,
    pub content: MessageDraft,
    pub reply_to: Option<ChannelEventId>,
    pub awaiting_receipt: bool,
}

fn recipient(bot: Option<&BotId>) -> &str {
    bot.map_or("", BotId::as_str)
}

fn next_revision() -> StorageResult<LocalMessageId> {
    Ok(LocalMessageId::new(u128::from_be_bytes(random_id()?))?)
}

impl LocalStore {
    /// Opening the editor establishes the identity required by all future edits.
    pub fn open_composition(
        &mut self,
        pairing: &Pairing,
        bot: Option<&BotId>,
    ) -> StorageResult<Composition> {
        let transaction = self.write()?;
        pairing.require_current(&transaction)?;
        let recipient = recipient(bot);
        let saved = read(&transaction, pairing, recipient)?;
        if let Some(composition) = saved {
            return Ok(composition);
        }
        let revision = next_revision()?;
        let content = MessageDraft::default();
        transaction.execute(
            "INSERT INTO compositions(pairing_id, recipient, local_id, content)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                pairing.id,
                recipient,
                revision.get().to_be_bytes(),
                encode(&content)?
            ],
        )?;
        transaction.commit()?;
        Ok(Composition {
            revision,
            content,
            reply_to: None,
            awaiting_receipt: false,
        })
    }

    /// Attachment bytes stay in the host until an explicit submission.
    pub fn save_composition(
        &mut self,
        pairing: &Pairing,
        bot: Option<&BotId>,
        expected: LocalMessageId,
        text: String,
        reply_to: Option<ChannelEventId>,
    ) -> StorageResult<LocalMessageId> {
        if (bot.is_some() && reply_to.is_some()) || text.len() > 256 * 1024 {
            return Err(RoamieError::InvalidTransition.into());
        }
        let revision = next_revision()?;
        let content = MessageDraft {
            text,
            attachments: Vec::new(),
        };
        let changed = self.connection.execute(
            "UPDATE compositions SET local_id=?4, content=?5, reply_to=?6
             WHERE pairing_id=?1 AND recipient=?2 AND local_id=?3 AND awaiting_receipt=0
               AND NOT EXISTS(SELECT 1 FROM pairing_denials WHERE pairing_id=?1)",
            params![
                pairing.id,
                recipient(bot),
                expected.get().to_be_bytes(),
                revision.get().to_be_bytes(),
                encode(&content)?,
                reply_to.map(event_key)
            ],
        )?;
        require_match(changed)?;
        Ok(revision)
    }

    /// An independent voice submission must leave the open editor untouched.
    pub fn enqueue_composition(
        &mut self,
        session: &mut StoredSession,
        revision: LocalMessageId,
        media: &[StagedAttachment],
        references: &[HistoryAttachment],
    ) -> StorageResult<MessageEnqueueReceipt> {
        // Reject oversized selections before resolving any history or staging bytes.
        MessageDraft::check_attachment_count(media.len().saturating_add(references.len()))?;
        let session_id = session.chat()?.version().session_id.clone();
        let snapshot = self.pairing_snapshot(&session.pairing)?;
        let mut composition = read(&snapshot, &session.pairing, "")?
            .filter(|draft| draft.revision == revision)
            .ok_or(RoamieError::StaleOperation)?;
        for upload in media {
            if upload.local_message_id != revision {
                return Err(RoamieError::InvalidAttachment.into());
            }
            composition
                .content
                .attachments
                .push(MessageAttachment::Staged {
                    attachment_id: upload.attachment_id,
                });
        }
        super::attachment_repo::insert_history_attachments(
            &snapshot,
            &session.pairing,
            &mut composition.content.attachments,
            references,
        )?;
        drop(snapshot);
        let input = SendMessageInput {
            local_message_id: revision,
            priority: proto::Priority::high(),
            draft: composition.content,
            reply_to: composition.reply_to.map(|event_id| MessageReference {
                channel: session_id.channel.clone(),
                event_id,
            }),
        };
        self.commit_transition(session, media, Some(revision), |chat| {
            chat.enqueue_message(input, &session_id)
        })
    }

    /// Freeze the exact uploaded parts and key before the first Control call.
    pub(crate) fn reserve_instruction(
        &mut self,
        pairing: &Pairing,
        bot: &BotId,
        revision: LocalMessageId,
        content: &MessageDraft,
    ) -> StorageResult<()> {
        let transaction = self.write()?;
        pairing.require_current(&transaction)?;
        let composition = read(&transaction, pairing, bot.as_str())?
            .filter(|draft| draft.revision == revision && draft.content.text == content.text)
            .ok_or(RoamieError::StaleOperation)?;
        if composition.awaiting_receipt {
            if composition.content != *content {
                return Err(RoamieError::StaleOperation.into());
            }
            return Ok(());
        }
        let changed = transaction.execute(
            "UPDATE compositions SET content=?4, awaiting_receipt=1
             WHERE pairing_id=?1 AND recipient=?2 AND local_id=?3",
            params![
                pairing.id,
                bot.as_str(),
                revision.get().to_be_bytes(),
                encode(content)?
            ],
        )?;
        require_match(changed)?;
        transaction.commit()?;
        Ok(())
    }

    /// A receipt or explicit local discard can release a reserved instruction.
    pub(crate) fn release_instruction(
        &mut self,
        pairing: &Pairing,
        bot: &BotId,
        revision: LocalMessageId,
    ) -> StorageResult<()> {
        let changed = self.connection.execute(
            "DELETE FROM compositions WHERE pairing_id=?1 AND recipient=?2 AND local_id=?3
             AND awaiting_receipt=1
             AND NOT EXISTS(SELECT 1 FROM pairing_denials WHERE pairing_id=?1)",
            params![pairing.id, bot.as_str(), revision.get().to_be_bytes()],
        )?;
        require_match(changed)
    }
}

fn require_match(changed: usize) -> StorageResult<()> {
    if changed == 1 {
        Ok(())
    } else {
        Err(RoamieError::StaleOperation.into())
    }
}

fn read(
    connection: &Connection,
    pairing: &Pairing,
    recipient: &str,
) -> StorageResult<Option<Composition>> {
    let row = connection
        .query_row(
            "SELECT local_id, content, reply_to, awaiting_receipt FROM compositions
         WHERE pairing_id=?1 AND recipient=?2",
            params![pairing.id, recipient],
            |row| {
                Ok((
                    row.get::<_, [u8; 16]>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<[u8; 8]>>(2)?,
                    row.get::<_, bool>(3)?,
                ))
            },
        )
        .optional()?;
    row.map(|(key, content, quote, awaiting_receipt)| {
        Ok(Composition {
            revision: LocalMessageId::new(u128::from_be_bytes(key))
                .map_err(|_| StorageError::Corrupt)?,
            content: decode(&content)?,
            reply_to: quote.map(event_id).transpose()?,
            awaiting_receipt,
        })
    })
    .transpose()
}
