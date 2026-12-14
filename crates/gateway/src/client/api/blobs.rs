// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Binary blob transfer (`/v1/blobs`), presigned tickets (`blob.presign`), and garbage collection
//! (`blob.sweep`) domain sub-client.

use std::convert::Infallible;
use std::sync::Arc;

use bytes::Bytes;
use futures_util::stream;
use proto::BlobId;
use proto::control::{BlobDisposition, BlobPresignReceipt, BlobPresignRequest, BlobSweepReport};
use proto::event::BlobData;
use proto::store::BlobMeta;
use reqwest::header::{AUTHORIZATION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, RANGE};
use serde_json::json;

const UPLOAD_PROGRESS_CHUNK_BYTES: usize = 64 * 1024;
type ProgressCallback = Arc<dyn Fn(u64, u64) + Send + Sync>;

use super::decode_value;
use crate::client::{
    BlobUploadReceipt, OMachineClient, check_http_status, header_str, map_reqwest_err,
    parse_content_range_total, parse_profile_version_header, verify_response_machine_id,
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
        let token = self.0.config.token.clone();
        let expected_mid = self.0.config.expected_machine_id.clone();
        let mime = data.mime;
        let name = data.name.as_deref().and_then(sanitize_header_filename);
        let raw_bytes = data.bytes;

        let (bytes, advertised_ver) = self
            .0
            .run_authenticated_http(true, move |http, base| {
                let token = token.clone();
                let expected_mid = expected_mid.clone();
                let mime = mime.clone();
                let name = name.clone();
                let raw_bytes = raw_bytes.clone();
                let progress_cb = progress_cb.clone();
                async move {
                    let url = match name.as_deref() {
                        Some(filename) => {
                            format!("{base}{PATH_BLOBS}?name={}", percent_encode_utf8(filename))
                        }
                        None => format!("{base}{PATH_BLOBS}"),
                    };
                    let mut req = http
                        .post(url)
                        .header(AUTHORIZATION, format!("Bearer {token}"))
                        .header(CONTENT_TYPE, mime);
                    req = match progress_cb {
                        Some(cb) => {
                            let total = u64::try_from(raw_bytes.len()).unwrap_or(u64::MAX);
                            cb(0, total);
                            if raw_bytes.is_empty() {
                                req.header(CONTENT_LENGTH, "0").body(raw_bytes)
                            } else {
                                let body_stream = stream::unfold(
                                    (raw_bytes, 0_usize, total, cb),
                                    |(buf, offset, total_bytes, cb)| async move {
                                        if offset >= buf.len() {
                                            return None;
                                        }
                                        let end = offset
                                            .saturating_add(UPLOAD_PROGRESS_CHUNK_BYTES)
                                            .min(buf.len());
                                        let chunk = buf.slice(offset..end);
                                        let sent = u64::try_from(end).unwrap_or(total_bytes);
                                        cb(sent, total_bytes);
                                        Some((
                                            Ok::<Bytes, Infallible>(chunk),
                                            (buf, end, total_bytes, cb),
                                        ))
                                    },
                                );
                                req.header(CONTENT_LENGTH, total.to_string())
                                    .body(reqwest::Body::wrap_stream(body_stream))
                            }
                        }
                        None => req.body(raw_bytes),
                    };
                    let resp = req.send().await.map_err(|e| map_reqwest_err(&e))?;
                    verify_response_machine_id(resp.headers(), expected_mid.as_ref())?;
                    let ver = parse_profile_version_header(resp.headers());
                    let resp = check_http_status(resp).await?;
                    let raw = resp.bytes().await.map_err(|e| map_reqwest_err(&e))?;
                    Ok((raw, ver))
                }
            })
            .await?;
        self.0.sync_identity_if_stale(advertised_ver).await;
        serde_json::from_slice(&bytes)
            .map_err(|err| GatewayError::Codec(format!("decode BlobUploadReceipt failed: {err}")))
    }

    /// Inspects blob metadata (`HEAD /v1/blobs/{id}`) without downloading payload bytes.
    pub async fn head(&self, id: &BlobId) -> Result<BlobMeta> {
        let id_owned = id.clone();
        let token = self.0.config.token.clone();
        let expected_mid = self.0.config.expected_machine_id.clone();
        let (meta, advertised_ver) = self
            .0
            .run_authenticated_http(true, move |http, base| {
                let id_owned = id_owned.clone();
                let token = token.clone();
                let expected_mid = expected_mid.clone();
                async move {
                    let url = format!("{base}{PATH_BLOBS}/{id_owned}");
                    let resp = http
                        .head(url)
                        .header(AUTHORIZATION, format!("Bearer {token}"))
                        .send()
                        .await
                        .map_err(|e| map_reqwest_err(&e))?;
                    verify_response_machine_id(resp.headers(), expected_mid.as_ref())?;
                    let ver = parse_profile_version_header(resp.headers());
                    let resp = check_http_status(resp).await?;
                    Ok((parse_blob_meta_headers(&id_owned, resp.headers()), ver))
                }
            })
            .await?;
        self.0.sync_identity_if_stale(advertised_ver).await;
        Ok(meta)
    }

    /// Downloads an entire binary asset (`GET /v1/blobs/{id}`).
    pub async fn download(&self, id: &BlobId) -> Result<BlobData> {
        let id_owned = id.clone();
        let token = self.0.config.token.clone();
        let expected_mid = self.0.config.expected_machine_id.clone();
        let (blob, advertised_ver) = self
            .0
            .run_authenticated_http(true, move |http, base| {
                let id_owned = id_owned.clone();
                let token = token.clone();
                let expected_mid = expected_mid.clone();
                async move {
                    let url = format!("{base}{PATH_BLOBS}/{id_owned}");
                    let resp = http
                        .get(url)
                        .header(AUTHORIZATION, format!("Bearer {token}"))
                        .send()
                        .await
                        .map_err(|e| map_reqwest_err(&e))?;
                    verify_response_machine_id(resp.headers(), expected_mid.as_ref())?;
                    let ver = parse_profile_version_header(resp.headers());
                    let resp = check_http_status(resp).await?;
                    let mime = header_str(resp.headers(), CONTENT_TYPE)
                        .unwrap_or("application/octet-stream")
                        .to_owned();
                    let name = header_str(resp.headers(), HEADER_BLOB_NAME)
                        .map(percent_decode_utf8)
                        .and_then(|decoded| sanitize_header_filename(&decoded));
                    let bytes = resp.bytes().await.map_err(|e| map_reqwest_err(&e))?;
                    Ok((BlobData::new(mime, name, bytes), ver))
                }
            })
            .await?;
        self.0.sync_identity_if_stale(advertised_ver).await;
        Ok(blob)
    }

    /// Downloads an inclusive byte range `[start, end]` (`GET /v1/blobs/{id}` with `Range`),
    /// returning `(slice_bytes, total_blob_bytes)` for resumable downloads.
    pub async fn download_range(&self, id: &BlobId, start: u64, end: u64) -> Result<(Bytes, u64)> {
        let id_owned = id.clone();
        let token = self.0.config.token.clone();
        let expected_mid = self.0.config.expected_machine_id.clone();
        let (result, advertised_ver) = self
            .0
            .run_authenticated_http(true, move |http, base| {
                let id_owned = id_owned.clone();
                let token = token.clone();
                let expected_mid = expected_mid.clone();
                async move {
                    let url = format!("{base}{PATH_BLOBS}/{id_owned}");
                    let resp = http
                        .get(url)
                        .header(AUTHORIZATION, format!("Bearer {token}"))
                        .header(RANGE, format!("bytes={start}-{end}"))
                        .send()
                        .await
                        .map_err(|e| map_reqwest_err(&e))?;
                    verify_response_machine_id(resp.headers(), expected_mid.as_ref())?;
                    let ver = parse_profile_version_header(resp.headers());
                    let resp = check_http_status(resp).await?;
                    let total = header_str(resp.headers(), CONTENT_RANGE)
                        .and_then(parse_content_range_total);
                    let bytes = resp.bytes().await.map_err(|e| map_reqwest_err(&e))?;
                    let resolved_total =
                        total.unwrap_or_else(|| u64::try_from(bytes.len()).unwrap_or(u64::MAX));
                    Ok(((bytes, resolved_total), ver))
                }
            })
            .await?;
        self.0.sync_identity_if_stale(advertised_ver).await;
        Ok(result)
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

fn parse_blob_meta_headers(id: &BlobId, headers: &reqwest::header::HeaderMap) -> BlobMeta {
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
