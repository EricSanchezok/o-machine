// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared classification for attachments already present in a conversation.

use serde::{Deserialize, Serialize};

/// File group for filtering message attachments. A category is a display
/// hint only. Always validate the actual media before decoding it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentCategory {
    /// A declared image, potentially requiring an external decoder.
    Photo,
    /// A document, spreadsheet, presentation or readable text file.
    Document,
    /// Audio, video, archives and unrecognized formats.
    Other,
}

impl AttachmentCategory {
    /// Ignore MIME parameters and case. Do not promote a file based on its name.
    #[must_use]
    pub fn from_mime(mime: &str) -> Self {
        let essence = mime
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let Some((family, format)) = essence.split_once('/') else {
            return Self::Other;
        };
        if format.is_empty() || format == "*" {
            return Self::Other;
        }
        match family {
            "image" => Self::Photo,
            "text" => Self::Document,
            "application"
                if matches!(
                    format,
                    "pdf"
                        | "rtf"
                        | "json"
                        | "xml"
                        | "epub+zip"
                        | "msword"
                        | "vnd.ms-excel"
                        | "vnd.ms-powerpoint"
                        | "vnd.apple.pages"
                        | "vnd.apple.numbers"
                        | "vnd.apple.keynote"
                ) || format.starts_with("vnd.openxmlformats-officedocument.")
                    || format.starts_with("vnd.oasis.opendocument.")
                    || format.starts_with("vnd.ms-word.")
                    || format.starts_with("vnd.ms-excel.")
                    || format.starts_with("vnd.ms-powerpoint.") =>
            {
                Self::Document
            }
            _ => Self::Other,
        }
    }

    /// Stable spelling used by companion filters and local indexes.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Photo => "photo",
            Self::Document => "document",
            Self::Other => "other",
        }
    }
}
