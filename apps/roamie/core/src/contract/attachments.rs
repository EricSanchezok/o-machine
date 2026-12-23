// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A library entry is the occurrence of an attachment in its source message.

use super::{blob::UploadedBlob, identifiers::ChannelEventId};
use proto::{BlobId, attachment::AttachmentCategory};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttachmentPosition {
    pub event_id: ChannelEventId,
    pub part_index: u32,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AttachmentQuery {
    pub category: Option<AttachmentCategory>,
    pub search: String,
    pub after: Option<AttachmentPosition>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MessageAttachmentEntry {
    pub position: AttachmentPosition,
    pub created_at_ms: i64,
    pub blob: UploadedBlob,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AttachmentPage {
    pub items: Vec<MessageAttachmentEntry>,
    pub next: Option<AttachmentPosition>,
}

/// A selection carries identity and order only. The authenticated history
/// supplies the original name and media type when the user actually sends.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryAttachment {
    pub draft_index: u32,
    pub position: AttachmentPosition,
    pub blob_id: BlobId,
}
