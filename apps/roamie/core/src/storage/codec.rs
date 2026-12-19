// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! SQL owns row layout and indexing. Nested value encodings are pinned by the
//! schema version and fixture tests. Never serialize a session or a gateway frame.

use serde::{Serialize, de::DeserializeOwned};

use super::{StorageError, StorageResult};
use crate::contract::identifiers::ChannelEventId;

pub(super) fn encode<T: Serialize>(value: &T) -> StorageResult<String> {
    serde_json::to_string(value).map_err(|_| StorageError::Corrupt)
}

pub(super) fn decode<T: DeserializeOwned>(value: &str) -> StorageResult<T> {
    serde_json::from_str(value).map_err(|_| StorageError::Corrupt)
}

pub(super) fn event_key(id: ChannelEventId) -> [u8; 8] {
    id.get().to_be_bytes()
}

pub(super) fn event_id(key: [u8; 8]) -> StorageResult<ChannelEventId> {
    ChannelEventId::new(u64::from_be_bytes(key)).map_err(|_| StorageError::Corrupt)
}

pub(super) fn random_id() -> StorageResult<[u8; 16]> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| StorageError::Unavailable)?;
    Ok(bytes)
}
