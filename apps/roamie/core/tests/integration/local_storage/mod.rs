// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Exercise durable outcomes with real files and independent connections.
mod attachments;
mod composition;
mod credentials;
mod delivery;
mod history;
mod media;
mod migrations;

use super::harness::{TestResult, online};
use o_machine_roamie_core::{
    contract::{
        chat::{MessageDraft, SendMessageInput},
        identifiers::{LocalMessageId, SessionGeneration},
        machine::{ChannelIdentity, MachineProfile, SessionId},
    },
    layout::RoamieLayout,
    storage::{LocalStore, Pairing},
};
use proto::{MachineId, SourceId};
use std::path::{Path, PathBuf};

pub(super) fn layout(root: &Path) -> TestResult<RoamieLayout> {
    let root = root.canonicalize()?;
    Ok(RoamieLayout::new(
        root.join("data"),
        root.join("cache"),
        root.join("logs"),
    )?)
}

pub(super) fn database_path(root: &Path) -> PathBuf {
    root.join("data/roamie/roamie.sqlite3")
}

pub(super) fn assert_database_integrity(root: &Path) -> TestResult {
    let db = rusqlite::Connection::open(database_path(root))?;
    let check: String = db.query_row("PRAGMA quick_check", [], |row| row.get(0))?;
    assert_eq!(check, "ok");
    assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
    Ok(())
}

fn identity(machine: u8) -> TestResult<SessionId> {
    Ok(SessionId {
        channel: ChannelIdentity {
            machine_id: MachineId::from_sha256_bytes(&[machine; 32]),
            source_id: SourceId::new("mobile:same-source")?,
        },
        generation: SessionGeneration::new(1)?,
    })
}

pub(super) fn register(store: &mut LocalStore, id: &SessionId) -> TestResult<Pairing> {
    Ok(store.register_pairing(MachineProfile {
        channel: id.channel.clone(),
        display_name: "Personal".to_owned(),
        planes: online().planes,
    })?)
}

pub(super) fn input(local_message_id: LocalMessageId) -> SendMessageInput {
    SendMessageInput {
        priority: proto::Priority::High,
        local_message_id,
        draft: MessageDraft {
            text: "offline from mobile".into(),
            attachments: vec![],
        },
        reply_to: None,
    }
}
