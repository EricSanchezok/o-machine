// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use proto::{BlobId, Presentation, Value, event::BlobData, id::is_valid_sha256_digest};
use sdk::OMachineClient;
use serde::Deserialize;

use crate::contract::{
    Answer, AnswerError, AnswerResult, MAX_COMBINED_DATA_BYTES, MAX_LAYOUT_BYTES,
    MAX_PROGRAM_BYTES, MAX_TOTAL_BYTES, Resource, ResourceKind, invalid,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Composition {
    layout: String,
    program: Option<String>,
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
/// Only syntax is checked here. No generated function runs on the producer.
pub async fn compose(client: &OMachineClient, args: Value) -> AnswerResult<Presentation> {
    let request: Composition = serde_json::from_value(args).map_err(|_| {
        invalid("Provide layout and optionally program and named file resources. Consult the component catalog.")
    })?;
    if request.resources.len() + usize::from(request.program.is_some())
        > proto::presentation::MAX_PRESENTATION_ASSETS
    {
        return Err(invalid(
            "Use up to 32 files including the optional program.",
        ));
    }
    let layout = source_text(client, request.layout, MAX_LAYOUT_BYTES).await?;
    let mut resources = Vec::new();
    let mut assets = Vec::new();
    for input in request.resources {
        if !is_valid_sha256_digest(&input.blob_id) || input.kind == ResourceKind::Program {
            return Err(invalid(
                "Give each data or image resource an existing file ID.",
            ));
        }
        resources.push(Resource {
            name: input.name,
            kind: input.kind,
        });
        assets.push(input.blob_id);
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
    let mut budget = MAX_TOTAL_BYTES - program.as_ref().map_or(0, String::len);
    let mut data_budget = MAX_COMBINED_DATA_BYTES;
    for (resource, id) in answer.resources.iter().zip(&assets) {
        let meta = client
            .blobs()
            .head(id)
            .await
            .map_err(|_| AnswerError::Unavailable)?;
        let size = usize::try_from(meta.size_bytes).map_err(|_| AnswerError::Unavailable)?;
        if size == 0 || size > budget.min(resource.kind.byte_limit()) {
            return Err(invalid(
                "Reduce data files to 512 KiB each, images to 2 MiB each and all resources to 4 MiB total.",
            ));
        }
        if resource.kind == ResourceKind::Data {
            data_budget = data_budget
                .checked_sub(size)
                .ok_or_else(|| invalid("Reduce the combined JSON input to 1 MiB."))?;
        }
        budget -= size;
    }
    if let Some(source) = program {
        let source = tokio::task::spawn_blocking(move || {
            crate::javascript::check_syntax(&source)?;
            Ok::<_, AnswerError>(source)
        })
        .await
        .map_err(|_| AnswerError::Computation)??;
        let data = BlobData::new("text/javascript", None, source.into_bytes());
        let expected = BlobId::from_content(&data.bytes);
        let receipt = client
            .blobs()
            .upload(data)
            .await
            .map_err(|_| AnswerError::Unavailable)?;
        if receipt.id != expected {
            return Err(AnswerError::Unavailable);
        }
        assets.push(receipt.id);
    }
    let document = answer.document(assets)?;
    client
        .blobs()
        .upload_presentation(&document)
        .await
        .map_err(|_| AnswerError::Unavailable)
}
