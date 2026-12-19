// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pending media lives under a stable local ID. No paths, bytes or signed URLs in snapshots.

use proto::BlobId;
use serde::{Deserialize, Serialize};

use super::identifiers::LocalAttachmentId;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UploadedBlob {
    pub blob_id: BlobId,
    pub mime: String,
    pub name: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum MessageAttachment {
    Staged { attachment_id: LocalAttachmentId },
    Uploaded { blob: UploadedBlob },
}

impl std::fmt::Debug for UploadedBlob {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("UploadedBlob")
            .field("has_name", &self.name.is_some())
            .finish_non_exhaustive()
    }
}
