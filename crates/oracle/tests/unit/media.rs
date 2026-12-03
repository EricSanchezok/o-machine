// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for multimodal `Part::Blob` materialization, size ceilings, and graceful degradation.

use kernel::oracle::ModelSpec;
use kernel::store::BlobStore;
use oracle::WireProtocol;
use oracle::media::{ResolvedPart, encode_base64, materialize_parts};
use proto::BlobId;
use proto::event::{BlobData, Part};
use serde_json::json;
use storage::in_memory::InMemoryBlobStore;

use crate::TestResult;

#[tokio::test]
async fn materializes_supported_blobs_and_degrades_missing_unsupported_or_oversized() -> TestResult
{
    let blobs = InMemoryBlobStore::new();
    let img_id = blobs
        .put(BlobData::new(
            "image/png",
            Some("screen.png".to_owned()),
            b"\x89PNG-demo".as_slice(),
        ))
        .await?;
    let big_id = blobs
        .put(BlobData::new(
            "application/pdf",
            Some("huge.pdf".to_owned()),
            vec![b'P'; 256],
        ))
        .await?;
    let missing_id =
        BlobId::new("sha256:0000000000000000000000000000000000000000000000000000000000000000")?;

    let spec = ModelSpec {
        id: "claude-sonnet-4-6".to_owned(),
        vendor: "anthropic".to_owned(),
        supported_mimes: vec![
            "text/*".to_owned(),
            "image/*".to_owned(),
            "application/pdf".to_owned(),
        ],
        max_context_tokens: 200_000,
        max_output_tokens: 8_192,
    };

    let parts = vec![
        Part::text("inspect these"),
        Part::blob(img_id.clone(), "image/png", Some("screen.png".to_owned())),
        Part::blob(
            big_id.clone(),
            "application/pdf",
            Some("huge.pdf".to_owned()),
        ),
        Part::blob(missing_id.clone(), "image/png", Some("gone.png".to_owned())),
        Part::blob(img_id, "video/mp4", Some("clip.mp4".to_owned())),
        Part::data("card", json!({ "ok": true })),
    ];

    let resolved = materialize_parts(&parts, &blobs, &spec, WireProtocol::Anthropic, 64).await?;
    assert_eq!(resolved.len(), 6);
    assert_eq!(resolved[0], ResolvedPart::Text("inspect these".to_owned()));
    assert!(matches!(
        &resolved[1],
        ResolvedPart::Binary { mime, bytes, .. } if mime == "image/png" && bytes.as_ref() == b"\x89PNG-demo"
    ));
    assert!(matches!(
        &resolved[2],
        ResolvedPart::Text(msg) if msg.contains("huge.pdf") && msg.contains("exceeds inline limit")
    ));
    assert!(matches!(
        &resolved[3],
        ResolvedPart::Text(msg) if msg.contains("gone.png") && msg.contains("expired or missing")
    ));
    assert!(matches!(
        &resolved[4],
        ResolvedPart::Text(msg) if msg.contains("clip.mp4") && msg.contains("not natively supported")
    ));
    assert!(matches!(
        &resolved[5],
        ResolvedPart::Text(msg) if msg.contains("[data:card]") && msg.contains("\"ok\":true")
    ));
    assert_eq!(encode_base64(b"hello"), "aGVsbG8=");
    Ok(())
}
