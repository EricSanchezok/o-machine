// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Validate manifest order, byte budgets and decoded imagery before presentation.
//! Only declared JSON data can reach the calculation. Never expose the client.

use base64::{Engine, engine::general_purpose::STANDARD};
use proto::{BlobId, PresentationDocument, presentation::MAX_PRESENTATION_BYTES};
use raster::{DecodeBudget, RasterFormat};
use sdk::{BlobPreview, OMachineClient};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

use crate::contract::{
    Answer, AnswerError, AnswerResult, MAX_COMBINED_DATA_BYTES, MAX_TOTAL_BYTES, ResourceKind,
    invalid,
};

// Limit transfers and raster decoding independently from interactive calculations.
// A slow download should not prevent an already visible answer from responding.
static TRANSFERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(3);

// Only the authenticated gateway can supply a rendition for an image
// that exceeded the client's own decode budget.
struct MissingPreview {
    name: String,
    source: BlobId,
    max_uri_bytes: usize,
}

pub struct PreparedAnswer {
    pub(super) answer: Answer,
    pub(super) data: Value,
    pub(super) images: BTreeMap<String, String>,
    pub(super) program: Option<String>,
    pub(super) initial_memory: std::sync::OnceLock<Value>,
}

impl PreparedAnswer {
    pub(super) async fn download(client: &OMachineClient, id: BlobId) -> AnswerResult<Self> {
        let permit = TRANSFERS
            .acquire()
            .await
            .map_err(|_| AnswerError::Unavailable)?;
        // Occurrences store a content address, not a guessed format. The
        // bounded download verifies that address, and the document decoder
        // checks the MIME type and the versioned layout before fetching assets.
        let blob = client
            .blobs()
            .download_bounded(&id, MAX_PRESENTATION_BYTES)
            .await?;
        let document = PresentationDocument::from_blob(&blob).map_err(invalid)?;
        let answer = Answer::from_document(&document)?;
        let mut remaining = MAX_TOTAL_BYTES;
        let mut bytes = Vec::with_capacity(document.assets.len());
        for (asset, resource) in document.assets.iter().zip(&answer.resources) {
            let blob = client
                .blobs()
                .download_bounded(asset, remaining.min(resource.kind.byte_limit()))
                .await?;
            remaining = remaining
                .checked_sub(blob.bytes.len())
                .ok_or(AnswerError::Unavailable)?;
            bytes.push(blob.bytes.to_vec());
        }
        let (result, mut permit) = tokio::task::spawn_blocking(move || {
            (Self::prepare(answer, &document.assets, bytes), permit)
        })
        .await
        .map_err(|_| AnswerError::Unavailable)?;
        let (mut prepared, missing) = result?;
        for image in missing {
            // The SDK binds the preview to the verified source id, size and
            // response digest. Apply the same local decode and URI limits.
            let rendition = client
                .blobs()
                .download_preview(&image.source, BlobPreview::Thumbnail)
                .await?
                .ok_or(AnswerError::Unavailable)?;
            let (uri, slot) = tokio::task::spawn_blocking(move || {
                (still_image(&rendition.bytes, image.max_uri_bytes), permit)
            })
            .await
            .map_err(|_| AnswerError::Unavailable)?;
            permit = slot;
            prepared.images.insert(image.name, uri?);
        }
        Ok(prepared)
    }

    /// Construct a verified view from caller-provided, already downloaded assets.
    pub fn from_bytes(document: &PresentationDocument, assets: Vec<Vec<u8>>) -> AnswerResult<Self> {
        let (prepared, missing) =
            Self::prepare(Answer::from_document(document)?, &document.assets, assets)?;
        if !missing.is_empty() {
            return Err(AnswerError::Unavailable);
        }
        Ok(prepared)
    }

    fn prepare(
        answer: Answer,
        ids: &[BlobId],
        assets: Vec<Vec<u8>>,
    ) -> AnswerResult<(Self, Vec<MissingPreview>)> {
        if assets.len() != ids.len() {
            return Err(AnswerError::Unavailable);
        }
        let mut remaining = MAX_TOTAL_BYTES;
        let mut data = Map::new();
        let mut images = BTreeMap::new();
        let mut missing = Vec::new();
        let mut program = None;
        let mut data_bytes = 0;
        let mut image_bytes_left = 2 * 1024 * 1024;
        let mut images_left = answer
            .resources
            .iter()
            .filter(|entry| entry.kind == ResourceKind::Image)
            .count();
        for ((resource, expected), bytes) in answer.resources.iter().zip(ids).zip(assets) {
            if bytes.is_empty()
                || bytes.len() > remaining.min(resource.kind.byte_limit())
                || &BlobId::from_content(&bytes) != expected
            {
                return Err(AnswerError::Unavailable);
            }
            remaining -= bytes.len();
            match resource.kind {
                ResourceKind::Data => {
                    let aliases = answer
                        .aliases
                        .iter()
                        .filter(|(_, target)| *target == &resource.name);
                    data_bytes += bytes.len() * (1 + aliases.clone().count());
                    if data_bytes > MAX_COMBINED_DATA_BYTES {
                        return Err(invalid("Reduce the combined JSON input to 1 MiB."));
                    }
                    let value: Value = serde_json::from_slice(&bytes)
                        .map_err(|_| invalid("Use valid JSON data."))?;
                    for (name, _) in aliases {
                        data.insert(name.clone(), value.clone());
                    }
                    data.insert(resource.name.clone(), value);
                }
                ResourceKind::Image => {
                    let max_uri_bytes = image_bytes_left / images_left;
                    images_left -= 1;
                    match still_image(&bytes, max_uri_bytes) {
                        Ok(preview) => {
                            image_bytes_left -= preview.len();
                            images.insert(resource.name.clone(), preview);
                        }
                        Err(_)
                            if RasterFormat::detect(&bytes).is_some_and(RasterFormat::is_heif) =>
                        {
                            image_bytes_left -= max_uri_bytes;
                            missing.push(MissingPreview {
                                name: resource.name.clone(),
                                source: expected.clone(),
                                max_uri_bytes,
                            });
                        }
                        Err(error) => return Err(error),
                    }
                }
                ResourceKind::Program => {
                    program = Some(String::from_utf8(bytes).map_err(|_| AnswerError::Computation)?);
                }
            }
        }
        Ok((
            Self {
                answer,
                data: Value::Object(data),
                images,
                program,
                initial_memory: std::sync::OnceLock::new(),
            },
            missing,
        ))
    }
}

fn still_image(bytes: &[u8], max_uri_bytes: usize) -> AnswerResult<String> {
    // Reserve the longer MIME prefix and whole Base64 groups before encoding.
    let payload = max_uri_bytes.saturating_sub("data:image/jpeg;base64,".len()) / 4 * 3;
    let preview = DecodeBudget {
        max_edge: 8192,
        max_bytes: 64 * 1024 * 1024,
    }
    .preview(bytes, 640, payload)
    .ok_or(AnswerError::Unavailable)?;
    Ok(format!(
        "data:{};base64,{}",
        preview.format.mime(),
        STANDARD.encode(preview.bytes)
    ))
}
