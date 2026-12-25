// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Renderer-independent, immutable message presentations. Only the reference travels on the tape.

use std::collections::BTreeSet;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::event::{BlobData, Event, EventKind, Part};
use crate::id::is_valid_sha256_digest;
use crate::{BlobId, Map, Value};

/// Reserved `Part::Data.kind` tag identifying a presentation reference.
pub const PRESENTATION_KIND: &str = "presentation";

/// Current presentation envelope and reference schema version (`v1`).
pub const PRESENTATION_VERSION: u16 = 1;

/// Canonical MIME type required for presentation document blobs.
pub const PRESENTATION_MIME: &str = "application/vnd.omachine.presentation+json";

/// Maximum serialized UTF-8 byte size of a presentation document (`256 KiB`).
pub const MAX_PRESENTATION_BYTES: usize = 256 * 1024;

/// Maximum number of distinct declared asset blob IDs per presentation document.
pub const MAX_PRESENTATION_ASSETS: usize = 32;

/// Maximum number of nested arrays and objects beneath the content root.
pub const MAX_PRESENTATION_DEPTH: usize = 64;

/// Maximum ASCII byte length of a single presentation format identifier.
pub const MAX_PRESENTATION_FORMAT_LEN: usize = 64;

/// Maximum ASCII byte length of the `x-o-machine-presentation-v1` header value.
pub const MAX_PRESENTATION_FORMATS_HEADER_BYTES: usize = 1024;

impl Part {
    /// Match the reserved kind even when an untrusted payload is malformed.
    #[must_use]
    pub fn is_presentation(&self) -> bool {
        matches!(self, Self::Data { kind, .. } if kind == PRESENTATION_KIND)
    }
}

fn valid_format(format: &str) -> bool {
    (1..=MAX_PRESENTATION_FORMAT_LEN).contains(&format.len())
        && format.as_bytes()[0].is_ascii_lowercase()
        && format
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

/// A reference to a document in the machine's existing content-addressed blob store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Presentation {
    pub version: u16,
    pub format: String,
    pub blob_id: BlobId,
}

impl Presentation {
    pub fn into_part(self) -> Part {
        Part::data(PRESENTATION_KIND, json!(self))
    }

    /// Unknown data kinds belong to their producers. Malformed reserved parts fail on input.
    pub fn from_part(part: &Part) -> Result<Option<Self>, &'static str> {
        let Part::Data { kind, payload } = part else {
            return Ok(None);
        };
        if kind != PRESENTATION_KIND {
            return Ok(None);
        }
        let reference =
            Self::deserialize(payload).map_err(|_| "malformed presentation reference")?;
        reference.validate()?;
        Ok(Some(reference))
    }

    /// Validate a deserialized or caller-constructed reference before using its blob ID.
    pub fn validate(&self) -> Result<(), &'static str> {
        validate_header(self.version, &self.format)?;
        if !is_valid_sha256_digest(&self.blob_id) {
            return Err("presentation blob ID must be a sha256 digest");
        }
        Ok(())
    }

    /// Validate before prepending sender attribution, which cannot serve as a text alternative.
    pub fn from_message(parts: &[Part]) -> Result<Option<Self>, &'static str> {
        let mut presentation = None;
        for part in parts {
            if let Some(reference) = Self::from_part(part)?
                && presentation.replace(reference).is_some()
            {
                return Err("a message may include only one presentation");
            }
        }
        if presentation.is_some()
            && !parts
                .iter()
                .any(|p| p.as_text().is_some_and(|s| !s.trim().is_empty()))
        {
            return Err("include non-empty text describing the presentation");
        }
        Ok(presentation)
    }
}

/// The content object belongs to the renderer. Only explicitly declared assets are retained.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresentationDocument {
    pub version: u16,
    pub format: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assets: Vec<BlobId>,
    pub content: Map<String, Value>,
}

// A producer can construct a deeper Value than a bounded JSON reader can deserialize.
// Reject it before recursive encoding and enforce the same limit on stored bytes.
fn within_content_depth(value: &Value, remaining: usize) -> bool {
    match value {
        Value::Object(object) => {
            remaining > 0
                && object
                    .values()
                    .all(|child| within_content_depth(child, remaining - 1))
        }
        Value::Array(array) => {
            remaining > 0
                && array
                    .iter()
                    .all(|child| within_content_depth(child, remaining - 1))
        }
        _ => true,
    }
}

impl PresentationDocument {
    fn validate(&self) -> Result<(), &'static str> {
        validate_header(self.version, &self.format)?;
        if self.content.is_empty() {
            return Err("presentation content must be a non-empty object");
        }
        if !self
            .content
            .values()
            .all(|value| within_content_depth(value, MAX_PRESENTATION_DEPTH))
        {
            return Err("presentation content is nested too deeply");
        }
        if self.assets.len() > MAX_PRESENTATION_ASSETS {
            return Err("too many presentation assets");
        }
        let mut unique = BTreeSet::new();
        for asset in &self.assets {
            if !is_valid_sha256_digest(asset) {
                return Err("presentation asset ID must be a sha256 digest");
            }
            if !unique.insert(asset) {
                return Err("presentation assets must not contain duplicate blob IDs");
            }
        }
        Ok(())
    }

    /// Encode a document for a regular blob upload.
    pub fn to_blob(&self) -> Result<BlobData, &'static str> {
        self.validate()?;
        let bytes = serde_json::to_vec(self).map_err(|_| "cannot encode presentation document")?;
        if bytes.len() > MAX_PRESENTATION_BYTES {
            return Err("presentation document exceeds 256 KiB");
        }
        Ok(BlobData::new(PRESENTATION_MIME, None, bytes))
    }

    /// Reject a large or unrelated attachment using a metadata-only lookup before reading.
    pub fn validate_metadata(mime: &str, size_bytes: u64) -> Result<(), &'static str> {
        if mime != PRESENTATION_MIME
            || size_bytes == 0
            || size_bytes > MAX_PRESENTATION_BYTES as u64
        {
            return Err("expected a presentation document of at most 256 KiB");
        }
        Ok(())
    }

    pub fn from_blob(blob: &BlobData) -> Result<Self, &'static str> {
        Self::validate_metadata(&blob.mime, blob.bytes.len() as u64)?;
        let document: Self =
            serde_json::from_slice(&blob.bytes).map_err(|_| "malformed presentation document")?;
        document.validate()?;
        Ok(document)
    }
}

fn validate_header(version: u16, format: &str) -> Result<(), &'static str> {
    if version != PRESENTATION_VERSION {
        return Err("unsupported presentation version");
    }
    if !valid_format(format) {
        return Err("malformed presentation format");
    }
    Ok(())
}

/// Formats this reader supports for v1. The empty set preserves text-only clients.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PresentationFormats(BTreeSet<String>);

impl FromStr for PresentationFormats {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if value.len() > MAX_PRESENTATION_FORMATS_HEADER_BYTES {
            return Err("presentation format list exceeds 1024 bytes");
        }
        let mut formats = BTreeSet::new();
        for format in value.split(',').map(|item| item.trim_matches([' ', '\t'])) {
            if !valid_format(format) {
                return Err("malformed presentation format");
            }
            formats.insert(format.to_owned());
        }
        Ok(Self(formats))
    }
}

impl PresentationFormats {
    /// Builds a validated v1 format set from an iterator of format identifiers.
    ///
    /// An empty iterator yields the default legacy text-only set. Rejects malformed format
    /// identifiers or sets whose canonical comma-separated header value exceeds
    /// [`MAX_PRESENTATION_FORMATS_HEADER_BYTES`].
    pub fn try_from_formats<I, S>(formats: I) -> Result<Self, &'static str>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut set = BTreeSet::new();
        for raw in formats {
            let format = raw.as_ref().trim_matches([' ', '\t']);
            if !valid_format(format) {
                return Err("malformed presentation format");
            }
            set.insert(format.to_owned());
        }
        let encoded_len: usize = set
            .iter()
            .map(String::len)
            .sum::<usize>()
            .saturating_add(set.len().saturating_sub(1));
        if encoded_len > MAX_PRESENTATION_FORMATS_HEADER_BYTES {
            return Err("presentation format list exceeds 1024 bytes");
        }
        Ok(Self(set))
    }

    /// Returns `true` when no presentation formats are advertised (legacy text-only mode).
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Returns the number of advertised presentation formats.
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Returns `true` if `format` is present in this advertised set.
    #[inline]
    #[must_use]
    pub fn contains(&self, format: &str) -> bool {
        self.0.contains(format)
    }

    /// Iterates over advertised format identifiers in canonical sorted order.
    #[inline]
    pub fn iter(&self) -> impl ExactSizeIterator<Item = &str> + DoubleEndedIterator {
        self.0.iter().map(String::as_str)
    }

    /// Canonical value for the v1 capability header. Omit it entirely on legacy clients.
    pub fn header_value(&self) -> Option<String> {
        (!self.0.is_empty()).then(|| {
            self.0
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(",")
        })
    }

    /// Apply to a reader's own copy only. Tool outputs are observations, never messages.
    pub fn project_event(&self, event: &mut Event) {
        let parts = match &mut event.kind {
            EventKind::User { parts } => parts,
            EventKind::Assistant(turn) => &mut turn.parts,
            EventKind::CapabilityResult { .. } => return,
        };
        self.project_parts(parts);
    }

    /// Preserve the text, attachments and every unrelated extension payload in order.
    pub fn project_parts(&self, parts: &mut Vec<Part>) {
        if self.needs_fallback(parts) {
            parts.retain(|part| !part.is_presentation());
        }
    }

    /// Check a shared message before copying it. Historical malformed or ambiguous
    /// references are never actionable, even if their format is supported.
    #[must_use]
    pub fn needs_fallback(&self, parts: &[Part]) -> bool {
        if self.0.is_empty() {
            return parts.iter().any(Part::is_presentation);
        }
        match Presentation::from_message(parts) {
            Ok(None) => false,
            Ok(Some(reference)) => !self.0.contains(&reference.format),
            Err(_) => true,
        }
    }
}
