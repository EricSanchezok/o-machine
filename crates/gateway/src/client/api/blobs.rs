// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Binary blob transfer (`/v1/blobs`), presigned tickets (`blob.presign`), and garbage collection
//! (`blob.sweep`) domain sub-client.

mod download;
mod preview;
pub use download::BlobChunk;
pub use preview::BlobInspection;

use std::sync::Arc;

use http::header::{AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE};
use http::{HeaderMap, HeaderValue};
use proto::control::{BlobDisposition, BlobPresignReceipt, BlobPresignRequest, BlobSweepReport};
use proto::event::BlobData;
use proto::store::BlobMeta;
use proto::{BlobId, Presentation, PresentationDocument};
use serde_json::json;

use super::decode_value;
use crate::client::transport::{HttpRequestBody, HttpRequestSpec, ProgressCallback};
use crate::client::{
    BlobUploadReceipt, HttpPolicy, OMachineClient, bearer_header_value, check_http_response,
    header_str, parse_profile_version_header, verify_response_machine_id,
};
use crate::error::{GatewayError, Result};
use crate::protocol::{
    HEADER_BLOB_NAME, HEADER_BLOB_PINNED, PATH_BLOBS, percent_decode_utf8, percent_encode_utf8,
    sanitize_header_filename,
};

/// Zero-cost borrowed sub-client for binary blob storage and GC (`/v1/blobs`, `blob.sweep`).
#[derive(Debug, Clone, Copy)]
pub struct BlobsApi<'a>(pub(super) &'a OMachineClient);

impl BlobsApi<'_> {
    /// Upload a draft and verify that its bytes, size, and MIME type survived deduplication.
    /// The document and its declared assets become durable when delivered in a message.
    pub async fn upload_presentation(
        &self,
        document: &PresentationDocument,
    ) -> Result<Presentation> {
        let blob = document
            .to_blob()
            .map_err(|reason| GatewayError::InvalidArgument(reason.to_owned()))?;
        let expected_size = blob.bytes.len() as u64;
        let blob_id = BlobId::from_content(&blob.bytes);
        let receipt = self.upload(blob).await?;
        if receipt.id != blob_id
            || receipt.mime != proto::presentation::PRESENTATION_MIME
            || receipt.size_bytes != expected_size
        {
            return Err(GatewayError::Codec(
                "stored blob does not match the presentation upload".to_owned(),
            ));
        }
        Ok(Presentation {
            version: document.version,
            format: document.format.clone(),
            blob_id,
        })
    }

    /// Fetch a bounded document and verify its MIME type, content address, and declared format
    /// before rendering.
    pub async fn download_presentation(
        &self,
        reference: &Presentation,
    ) -> Result<PresentationDocument> {
        reference
            .validate()
            .map_err(|reason| GatewayError::InvalidArgument(reason.to_owned()))?;
        let blob = self
            .download_bounded(
                &reference.blob_id,
                proto::presentation::MAX_PRESENTATION_BYTES,
            )
            .await?;
        PresentationDocument::validate_metadata(&blob.mime, blob.bytes.len() as u64)
            .map_err(|reason| GatewayError::Codec(reason.to_owned()))?;
        let document = PresentationDocument::from_blob(&blob)
            .map_err(|reason| GatewayError::Codec(reason.to_owned()))?;
        if document.version != reference.version || document.format != reference.format {
            return Err(GatewayError::Codec(
                "presentation reference does not match its document".to_owned(),
            ));
        }
        Ok(document)
    }

    /// Uploads raw binary bytes directly (`POST /v1/blobs`, zero Base64 bloat).
    pub async fn upload(&self, data: BlobData) -> Result<BlobUploadReceipt> {
        self.upload_inner(data, None).await
    }

    /// Uploads raw binary bytes directly (`POST /v1/blobs`) while reporting streaming byte
    /// progress (`bytes_sent`, `total_bytes`) as zero-copy `64 KiB` chunks enter the HTTP stream.
    pub async fn upload_with_progress<F>(
        &self,
        data: BlobData,
        on_progress: F,
    ) -> Result<BlobUploadReceipt>
    where
        F: Fn(u64, u64) + Send + Sync + 'static,
    {
        self.upload_inner(data, Some(Arc::new(on_progress))).await
    }

    async fn upload_inner(
        &self,
        data: BlobData,
        progress_cb: Option<ProgressCallback>,
    ) -> Result<BlobUploadReceipt> {
        let auth_header = bearer_header_value(&self.0.config.token)?;
        let expected_mid = self.0.config.expected_machine_id.clone();
        let mime_header = HeaderValue::from_str(&data.mime).map_err(|err| {
            GatewayError::InvalidArgument(format!("invalid Content-Type '{}': {err}", data.mime))
        })?;
        let name = data.name.as_deref().and_then(sanitize_header_filename);
        let raw_bytes = data.bytes;

        let (bytes, advertised_ver) = self
            .0
            .run_http(
                HttpPolicy::AuthenticatedIdempotent,
                move |transport, base| {
                    let auth_header = auth_header.clone();
                    let expected_mid = expected_mid.clone();
                    let mime_header = mime_header.clone();
                    let name = name.clone();
                    let raw_bytes = raw_bytes.clone();
                    let progress_cb = progress_cb.clone();
                    async move {
                        let path = match name.as_deref() {
                            Some(filename) => {
                                format!("{PATH_BLOBS}?name={}", percent_encode_utf8(filename))
                            }
                            None => PATH_BLOBS.to_owned(),
                        };
                        let body = match progress_cb {
                            Some(on_progress) => HttpRequestBody::BytesWithProgress {
                                bytes: raw_bytes,
                                on_progress,
                            },
                            None => HttpRequestBody::Bytes(raw_bytes),
                        };
                        let mut req = HttpRequestSpec::post(path, body);
                        req.headers.insert(AUTHORIZATION, auth_header);
                        req.headers.insert(CONTENT_TYPE, mime_header);
                        let resp = transport.send_http(&base, req).await?;
                        verify_response_machine_id(&resp.headers, expected_mid.as_ref())?;
                        let ver = parse_profile_version_header(&resp.headers);
                        let resp = check_http_response(resp)?;
                        Ok((resp.body, ver))
                    }
                },
            )
            .await?;
        self.0.sync_identity_if_stale(advertised_ver).await;
        serde_json::from_slice(&bytes)
            .map_err(|err| GatewayError::Codec(format!("decode BlobUploadReceipt failed: {err}")))
    }

    /// Inspects blob metadata (`HEAD /v1/blobs/{id}`) without downloading payload bytes.
    pub async fn head(&self, id: &BlobId) -> Result<BlobMeta> {
        Ok(self.inspect(id).await?.metadata)
    }

    /// Inspect the original and negotiate optional preview support without a body.
    pub async fn inspect(&self, id: &BlobId) -> Result<BlobInspection> {
        let id_owned = id.clone();
        let auth_header = bearer_header_value(&self.0.config.token)?;
        let expected_mid = self.0.config.expected_machine_id.clone();
        let (meta, advertised_ver) = self
            .0
            .run_http(
                HttpPolicy::AuthenticatedIdempotent,
                move |transport, base| {
                    let id_owned = id_owned.clone();
                    let auth_header = auth_header.clone();
                    let expected_mid = expected_mid.clone();
                    async move {
                        let mut req = HttpRequestSpec::head(format!("{PATH_BLOBS}/{id_owned}"));
                        req.headers.insert(AUTHORIZATION, auth_header);
                        let resp = transport.send_http(&base, req).await?;
                        verify_response_machine_id(&resp.headers, expected_mid.as_ref())?;
                        let ver = parse_profile_version_header(&resp.headers);
                        let resp = check_http_response(resp)?;
                        let supports_previews =
                            header_str(&resp.headers, crate::protocol::HEADER_BLOB_PREVIEWS)
                                == Some(crate::protocol::BLOB_PREVIEW_VERSION);
                        Ok((
                            BlobInspection {
                                metadata: parse_blob_meta_headers(&id_owned, &resp.headers),
                                supports_previews,
                            },
                            ver,
                        ))
                    }
                },
            )
            .await?;
        self.0.sync_identity_if_stale(advertised_ver).await;
        Ok(meta)
    }

    /// Mints a short-lived Ed25519-signed `?ticket=` download URL for `id` (`"blob.presign"`).
    pub async fn presign(
        &self,
        id: &BlobId,
        ttl_secs: Option<u64>,
        disposition: BlobDisposition,
    ) -> Result<BlobPresignReceipt> {
        let req = BlobPresignRequest {
            id: id.clone(),
            ttl_secs,
            disposition,
        };
        let body = serde_json::to_value(&req).map_err(|err| {
            GatewayError::Codec(format!("serialize BlobPresignRequest failed: {err}"))
        })?;
        let payload = self.0.control_ok("blob.presign", body).await?;
        decode_value("blob.presign", payload)
    }

    /// Sweeps expired unpinned ephemeral blobs (`"blob.sweep"`).
    pub async fn sweep(&self, ttl_ms: Option<i64>) -> Result<BlobSweepReport> {
        let req = ttl_ms.map_or_else(|| json!({}), |ms| json!({ "ttl_ms": ms }));
        let payload = self.0.control_ok("blob.sweep", req).await?;
        decode_value("blob.sweep", payload)
    }
}

fn parse_blob_meta_headers(id: &BlobId, headers: &HeaderMap) -> BlobMeta {
    let mime = header_str(headers, CONTENT_TYPE)
        .unwrap_or("application/octet-stream")
        .to_owned();
    let name = header_str(headers, HEADER_BLOB_NAME)
        .map(percent_decode_utf8)
        .and_then(|decoded| sanitize_header_filename(&decoded));
    let size_bytes = header_str(headers, CONTENT_LENGTH)
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let pinned = header_str(headers, HEADER_BLOB_PINNED).is_some_and(|s| s == "true");
    BlobMeta {
        id: id.clone(),
        mime,
        name,
        size_bytes,
        pinned,
    }
}
