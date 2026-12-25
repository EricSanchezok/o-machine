// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use proto::{BlobId, Presentation, Value, event::BlobData, id::is_valid_sha256_digest};
use sdk::OMachineClient;
use serde::Deserialize;
use serde_json::Map;
use std::collections::BTreeMap;

use crate::contract::{
    Answer, AnswerError, AnswerResult, MAX_COMBINED_DATA_BYTES, MAX_LAYOUT_BYTES,
    MAX_PROGRAM_BYTES, MAX_TOTAL_BYTES, Resource, ResourceKind, invalid,
};
use crate::projection::{self, Purpose};

// Cancellation must not free capacity while a blocking compilation is live.
static COMPILERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

const MAX_INLINE_DATA_BYTES: usize = 16 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Composition {
    layout: String,
    program: Option<String>,
    #[serde(default)]
    data: Map<String, Value>,
    #[serde(default)]
    resources: Vec<InputResource>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InputResource {
    name: String,
    kind: ResourceKind,
    blob_id: BlobId,
}

async fn source_text(client: &OMachineClient, input: String, limit: usize) -> AnswerResult<String> {
    if input.len() > limit {
        return Err(invalid("Reduce this text to 49152 UTF-8 bytes or less."));
    }
    if !input.starts_with("sha256:") {
        return Ok(input);
    }
    if !is_valid_sha256_digest(&input) {
        return Err(invalid("Use a complete file ID."));
    }
    let id = BlobId::new(input).map_err(|_| invalid("Use a valid file ID."))?;
    let source = client
        .blobs()
        .download_bounded(&id, limit)
        .await
        .map_err(|_| AnswerError::Unavailable)?;
    String::from_utf8(source.bytes.to_vec()).map_err(|_| invalid("Provide a UTF-8 text file."))
}

/// The caller can reuse the reference with any of the standard messaging tools.
/// Fixed inputs can be checked here. Generated functions never run on the producer.
pub async fn compose(client: &OMachineClient, args: Value) -> AnswerResult<Presentation> {
    let request: Composition = serde_json::from_value(args).map_err(|_| {
        invalid("Provide layout and optional program, data object and named file resources. Consult the component catalog.")
    })?;
    if request.resources.len() + request.data.len() + usize::from(request.program.is_some())
        > proto::presentation::MAX_PRESENTATION_ASSETS
    {
        return Err(invalid(
            "Use at most 32 sources including named data and the optional program.",
        ));
    }
    if serde_json::to_vec(&request.data).map_or(true, |bytes| bytes.len() > MAX_INLINE_DATA_BYTES) {
        return Err(invalid(
            "Limit inline data to 16 KiB of JSON. Reference larger inputs as files.",
        ));
    }
    let layout = source_text(client, request.layout, MAX_LAYOUT_BYTES).await?;
    let mut resources = Vec::new();
    for input in &request.resources {
        if !is_valid_sha256_digest(&input.blob_id) || input.kind == ResourceKind::Program {
            return Err(invalid(
                "Give each data or image resource an existing file ID.",
            ));
        }
        resources.push(Resource {
            name: input.name.clone(),
            kind: input.kind,
        });
    }
    let mut uploads = Vec::new();
    for (name, value) in &request.data {
        let bytes = serde_json::to_vec(value)
            .map_err(|_| invalid("Use valid JSON for each data source."))?;
        resources.push(Resource {
            name: name.clone(),
            kind: ResourceKind::Data,
        });
        uploads.push(BlobData::new("application/json", None, bytes));
    }
    let program = if let Some(input) = request.program {
        let source = source_text(client, input, MAX_PROGRAM_BYTES).await?;
        resources.push(Resource {
            name: "program".into(),
            kind: ResourceKind::Program,
        });
        Some(source)
    } else {
        None
    };
    let answer = Answer::compile(&layout, resources)?;
    projection::render(
        Purpose::Preflight,
        &answer,
        &Value::Object(answer.initial_state()),
        &Value::Null,
        &Value::Object(request.data),
    )?;
    if let Some(source) = program {
        let permit = COMPILERS
            .acquire()
            .await
            .map_err(|_| AnswerError::Computation)?;
        let source = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            crate::javascript::check_syntax(&source)?;
            Ok::<_, AnswerError>(source)
        })
        .await
        .map_err(|_| AnswerError::Computation)??;
        uploads.push(BlobData::new("text/javascript", None, source.into_bytes()));
    }
    store_answer(client, &answer, request.resources, uploads).await
}

async fn store_answer(
    client: &OMachineClient,
    answer: &Answer,
    files: Vec<InputResource>,
    uploads: Vec<BlobData>,
) -> AnswerResult<Presentation> {
    // Build and validate the complete ordered manifest before writing any
    // temporary files, including duplicate content across different names.
    let mut assets: Vec<_> = files.into_iter().map(|file| file.blob_id).collect();
    let mut pending = BTreeMap::new();
    for file in uploads {
        let id = BlobId::from_content(&file.bytes);
        if !assets.contains(&id) {
            pending.insert(id.clone(), file);
        }
        assets.push(id);
    }
    let document = answer.document(assets.clone())?;
    check_asset_sizes(client, &answer.resources, &assets, &pending).await?;
    for (expected, file) in pending {
        let receipt = client
            .blobs()
            .upload(file)
            .await
            .map_err(|_| AnswerError::Unavailable)?;
        if receipt.id != expected {
            return Err(AnswerError::Unavailable);
        }
    }
    client
        .blobs()
        .upload_presentation(&document)
        .await
        .map_err(|_| AnswerError::Unavailable)
}

async fn check_asset_sizes(
    client: &OMachineClient,
    resources: &[Resource],
    assets: &[BlobId],
    pending: &BTreeMap<BlobId, BlobData>,
) -> AnswerResult<()> {
    // Files are transferred once per digest. A JSON alias still becomes
    // a separate value in the interpreter's input, so charge every name.
    let mut sizes = BTreeMap::new();
    let mut transfer_budget = MAX_TOTAL_BYTES;
    let mut data_budget = MAX_COMBINED_DATA_BYTES;
    for (resource, id) in resources.iter().zip(assets) {
        let size = if let Some(&known) = sizes.get(id) {
            known
        } else {
            let size = if let Some(file) = pending.get(id) {
                file.bytes.len()
            } else {
                let meta = client
                    .blobs()
                    .head(id)
                    .await
                    .map_err(|_| AnswerError::Unavailable)?;
                usize::try_from(meta.size_bytes).map_err(|_| AnswerError::Unavailable)?
            };
            transfer_budget = transfer_budget
                .checked_sub(size)
                .ok_or_else(|| invalid("Reduce the distinct files to 4 MiB total."))?;
            sizes.insert(id, size);
            size
        };
        if size == 0 || size > resource.kind.byte_limit() {
            return Err(invalid(
                "Use nonempty files up to 512 KiB for JSON, 2 MiB for an image and 48 KiB for a program.",
            ));
        }
        if resource.kind == ResourceKind::Data {
            data_budget = data_budget
                .checked_sub(size)
                .ok_or_else(|| invalid("Reduce the combined JSON input to 1 MiB."))?;
        }
    }
    Ok(())
}
