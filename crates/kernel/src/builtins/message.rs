// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One input contract for sending, talking, and optional Bot messages.

use proto::event::Part;
use proto::{BlobId, Value};
use serde_json::json;

use crate::error::{KernelError, Result};
use crate::store::BlobStore;
use crate::store::presentation::resolve_presentation;

pub(super) fn message_text_schema(description: &str) -> Value {
    json!({
        "type": "string",
        "description": description
    })
}

pub(super) fn message_blobs_schema(description: &str) -> Value {
    json!({
        "type": "array",
        "items": { "type": "string", "minLength": 1, "description": "An existing file or media blob ID." },
        "description": description
    })
}

pub(super) fn message_presentation_schema() -> Value {
    json!({
        "type": "string",
        "pattern": "^sha256:[0-9a-f]{64}$",
        "description": "Optional existing presentation blob ID to attach unchanged (requires non-empty `text` summarizing it). Omit for ordinary files or when no presentation is available."
    })
}

const EMPTY_MESSAGE: &str =
    "message must include non-empty 'text' or at least one blob ID in 'blobs'";

pub(super) async fn resolve_required_message_parts(
    args: &Value,
    blobs: &dyn BlobStore,
) -> Result<Vec<Part>> {
    let parts = resolve_parts(args, blobs).await?;
    if parts.is_empty() {
        return Err(KernelError::InvalidArgument(EMPTY_MESSAGE.to_owned()));
    }
    Ok(parts)
}

pub(super) async fn resolve_optional_message_parts(
    args: &Value,
    blobs: &dyn BlobStore,
    omit_hint: &str,
) -> Result<Option<Vec<Part>>> {
    if ["text", "blobs", "presentation"]
        .iter()
        .all(|key| args.get(key).is_none_or(Value::is_null))
    {
        return Ok(None);
    }
    let parts = resolve_parts(args, blobs).await?;
    if parts.is_empty() {
        return Err(KernelError::InvalidArgument(format!(
            "{EMPTY_MESSAGE}. Omit 'text', 'blobs' and 'presentation' to {omit_hint}"
        )));
    }
    Ok(Some(parts))
}

async fn resolve_parts(args: &Value, blobs: &dyn BlobStore) -> Result<Vec<Part>> {
    let mut parts = Vec::new();
    if let Some(raw_text) = args.get("text") {
        match raw_text {
            Value::String(s) if !s.trim().is_empty() => parts.push(Part::text(s.clone())),
            Value::Null | Value::String(_) => {}
            _ => {
                return Err(KernelError::InvalidArgument(
                    "invalid 'text': expected string".to_owned(),
                ));
            }
        }
    }
    // Validate pure in-memory rules before touching BlobStore.
    let presentation_id = match args.get("presentation") {
        None | Some(Value::Null) => None,
        Some(value) => {
            if !parts.iter().any(|part| part.as_text().is_some()) {
                return Err(KernelError::InvalidArgument(
                    "include non-empty 'text' describing the presentation".to_owned(),
                ));
            }
            let raw_id = value.as_str().ok_or_else(|| {
                KernelError::InvalidArgument(
                    "use an existing presentation blob ID or omit 'presentation'".to_owned(),
                )
            })?;
            Some(BlobId::new(raw_id)?)
        }
    };
    let mut blob_ids = Vec::new();
    if let Some(raw_blobs) = args.get("blobs") {
        match raw_blobs {
            Value::Null => {}
            Value::Array(items) => {
                for (idx, item) in items.iter().enumerate() {
                    let raw_id = item.as_str().ok_or_else(|| {
                        KernelError::InvalidArgument(format!(
                            "invalid 'blobs[{idx}]': expected non-empty blob ID string"
                        ))
                    })?;
                    blob_ids.push(BlobId::new(raw_id.trim())?);
                }
            }
            _ => {
                return Err(KernelError::InvalidArgument(
                    "invalid 'blobs': expected array of blob ID strings".to_owned(),
                ));
            }
        }
    }
    for id in blob_ids {
        let meta = blobs.head(&id).await?;
        parts.push(Part::blob(meta.id, meta.mime, meta.name));
    }
    if let Some(id) = presentation_id {
        let presentation = resolve_presentation(blobs, id).await?;
        parts.push(presentation.into_part());
    }
    Ok(parts)
}
