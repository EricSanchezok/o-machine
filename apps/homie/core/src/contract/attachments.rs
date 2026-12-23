// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Library commands use exact string cursors, including beyond the safe JS integer range.

use proto::attachment::AttachmentCategory;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// One scan of the paired conversation. A continuation stays on the original session.
#[derive(Clone, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AttachmentQuery {
    pub session: Option<String>,
    pub before_id: Option<String>,
    #[ts(type = "'photo' | 'document' | 'other' | null")]
    pub category: Option<AttachmentCategory>,
    pub search: String,
}

/// An occurrence is distinct even when another message has the same content address.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AttachmentReference {
    pub session: String,
    pub event_id: String,
    pub part_index: u32,
    pub blob_id: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ConversationAttachment {
    pub reference: AttachmentReference,
    #[ts(type = "number")]
    pub created_at_ms: i64,
    #[ts(type = "'photo' | 'document' | 'other'")]
    pub category: AttachmentCategory,
    pub name: Option<String>,
    pub mime: String,
}

/// A sparse page can have a cursor even when no attachments matched.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentPage {
    pub session: String,
    pub items: Vec<ConversationAttachment>,
    pub next_before_id: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PreviewSize {
    Thumbnail,
    Viewer,
}

/// The `WebView` receives an opaque, short-lived URL scoped to one rendition.
#[derive(Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BlobPreviewInput {
    pub session: String,
    pub blob_id: String,
    pub size: PreviewSize,
}
