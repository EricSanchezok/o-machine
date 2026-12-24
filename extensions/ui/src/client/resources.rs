// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Validate manifest order, byte budgets and decoded imagery before presentation.
//! Only declared JSON data can reach the calculation. Never expose the client.

use base64::{Engine, engine::general_purpose::STANDARD};
use image::{DynamicImage, ImageFormat};
use proto::{BlobId, PresentationDocument, presentation::MAX_PRESENTATION_BYTES};
use raster::{AnimationPolicy, DecodeBudget};
use sdk::OMachineClient;
use serde_json::{Map, Value};
use std::collections::BTreeMap;

use crate::contract::{
    Answer, AnswerError, AnswerResult, MAX_COMBINED_DATA_BYTES, MAX_TOTAL_BYTES, ResourceKind,
    invalid,
};

// Limit transfers and raster decoding independently from interactive calculations.
// A slow download should not prevent an already visible answer from responding.
static TRANSFERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(3);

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
            .await
            .map_err(|_| AnswerError::Unavailable)?;
        let document = PresentationDocument::from_blob(&blob).map_err(invalid)?;
        let answer = Answer::from_document(&document)?;
        let mut remaining = MAX_TOTAL_BYTES;
        let mut bytes = Vec::with_capacity(document.assets.len());
        for (asset, resource) in document.assets.iter().zip(&answer.resources) {
            let blob = client
                .blobs()
                .download_bounded(asset, remaining.min(resource.kind.byte_limit()))
                .await
                .map_err(|_| AnswerError::Unavailable)?;
            remaining = remaining
                .checked_sub(blob.bytes.len())
                .ok_or(AnswerError::Unavailable)?;
            bytes.push(blob.bytes.to_vec());
        }
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            Self::prepare(answer, &document.assets, bytes)
        })
        .await
        .map_err(|_| AnswerError::Unavailable)?
    }

    /// Construct a verified view from caller-provided, already downloaded assets.
    pub fn from_bytes(document: &PresentationDocument, assets: Vec<Vec<u8>>) -> AnswerResult<Self> {
        Self::prepare(Answer::from_document(document)?, &document.assets, assets)
    }

    fn prepare(answer: Answer, ids: &[BlobId], assets: Vec<Vec<u8>>) -> AnswerResult<Self> {
        if assets.len() != ids.len() {
            return Err(AnswerError::Unavailable);
        }
        let mut remaining = MAX_TOTAL_BYTES;
        let mut data = Map::new();
        let mut images = BTreeMap::new();
        let mut program = None;
        let mut data_bytes = 0;
        let mut image_bytes = 0;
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
                    data_bytes += bytes.len();
                    if data_bytes > MAX_COMBINED_DATA_BYTES {
                        return Err(invalid("Reduce the combined JSON input to 1 MiB."));
                    }
                    let value = serde_json::from_slice(&bytes)
                        .map_err(|_| invalid("Use valid JSON data."))?;
                    data.insert(resource.name.clone(), value);
                }
                ResourceKind::Image => {
                    let preview = still_image(&bytes)?;
                    image_bytes += preview.len();
                    if image_bytes > 2 * 1024 * 1024 {
                        return Err(invalid("Reduce the number or size of images."));
                    }
                    images.insert(resource.name.clone(), preview);
                }
                ResourceKind::Program => {
                    program = Some(String::from_utf8(bytes).map_err(|_| AnswerError::Computation)?);
                }
            }
        }
        Ok(Self {
            answer,
            data: Value::Object(data),
            images,
            program,
            initial_memory: std::sync::OnceLock::new(),
        })
    }
}

fn still_image(bytes: &[u8]) -> AnswerResult<String> {
    let format = image::guess_format(bytes).map_err(|_| AnswerError::Unavailable)?;
    if !matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP
    ) {
        return Err(AnswerError::Unavailable);
    }
    let decoder = DecodeBudget {
        max_edge: 4096,
        max_bytes: 32 * 1024 * 1024,
    }
    .open(bytes, format, AnimationPolicy::Skip)
    .ok_or(AnswerError::Unavailable)?;
    let image = DynamicImage::from_decoder(decoder).map_err(|_| AnswerError::Unavailable)?;
    let mut png = std::io::Cursor::new(Vec::new());
    let preview = if image.width().max(image.height()) > 640 {
        image.thumbnail(640, 640)
    } else {
        image
    };
    preview
        .write_to(&mut png, ImageFormat::Png)
        .map_err(|_| AnswerError::Unavailable)?;
    Ok(format!(
        "data:image/png;base64,{}",
        STANDARD.encode(png.into_inner())
    ))
}
