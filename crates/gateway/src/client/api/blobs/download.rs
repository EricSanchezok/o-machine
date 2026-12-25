// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Open the authenticated response once. Failover before delivery is handled
//! by the endpoint selector. After delivery only an exact suffix may follow.

use std::time::Duration;

use bytes::{Bytes, BytesMut};
use http::header::{ACCEPT_ENCODING, AUTHORIZATION, CONTENT_LENGTH, CONTENT_RANGE, RANGE};
use http::{HeaderMap, HeaderValue, StatusCode};
use proto::BlobId;
use proto::event::BlobData;
use proto::store::BlobMeta;
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncWrite, AsyncWriteExt as _};
use tokio::time::timeout;

use super::{BlobsApi, parse_blob_meta_headers};
use crate::client::transport::{HttpRequestSpec, HttpResponseData, HttpResponseStream};
use crate::client::{
    HttpPolicy, bearer_header_value, header_str, http_response_error, parse_content_range_total,
    parse_profile_version_header,
};
use crate::error::{GatewayError, Result};
use crate::protocol::PATH_BLOBS;

const MAX_BODY_RETRIES: usize = 2;
pub(super) const MAX_TRANSFER: Duration = Duration::from_secs(3600);
const MIN_BYTES_PER_SECOND: u64 = 16 * 1024;

pub(super) fn transfer_budget(idle: Duration, bytes: u64) -> Duration {
    idle.saturating_add(Duration::from_secs(bytes.div_ceil(MIN_BYTES_PER_SECOND)))
        .min(MAX_TRANSFER)
}

// Ranges, derivatives and proxy-reframed responses are bounded in memory.
// Use the same progress and lifetime limits as a streaming original.
pub(super) async fn collect_download(
    response: HttpResponseStream,
    limit: usize,
    idle: Duration,
) -> Result<HttpResponseData> {
    let size = if response.headers.contains_key(CONTENT_LENGTH) {
        content_length(&response.headers)?
    } else {
        limit as u64
    };
    timeout(transfer_budget(idle, size), response.collect(limit, idle))
        .await
        .map_err(|_| GatewayError::Timeout("blob transfer budget exhausted".to_owned()))?
}

/// An ordered block of provisional content. Publish the destination only
/// after the enclosing download succeeds, including its final digest check.
pub struct BlobChunk<'a> {
    /// Absolute byte offset in the original.
    pub offset: usize,
    /// Size of the complete original.
    pub total_bytes: usize,
    /// Borrowed until the consumer returns.
    pub bytes: &'a [u8],
}

impl BlobsApi<'_> {
    /// Downloads and verifies an entire binary asset.
    pub async fn download(&self, id: &BlobId) -> Result<BlobData> {
        self.download_bounded(id, usize::MAX).await
    }

    /// Verify the advertised length against a caller budget before buffering.
    pub async fn download_bounded(&self, id: &BlobId, max_bytes: usize) -> Result<BlobData> {
        let mut content = BytesMut::new();
        let meta = self
            .download_to(id, max_bytes, |chunk| {
                content.extend_from_slice(chunk.bytes);
                Ok(())
            })
            .await?;
        Ok(BlobData::new(meta.mime, meta.name, content.freeze()))
    }

    /// Streams a bounded original to a synchronous sink. A transport interruption
    /// resumes from the last accepted byte. A sink error or cancellation stops
    /// immediately. Callers must discard partial output on any failure. When a
    /// proxy omits the length, staging uses the caller's bound or the default
    /// upload budget for callers passing `usize::MAX`.
    pub async fn download_to(
        &self,
        id: &BlobId,
        max_bytes: usize,
        mut consume: impl FnMut(BlobChunk<'_>) -> std::io::Result<()> + Send,
    ) -> Result<BlobMeta> {
        self.transfer_original(id, max_bytes, Destination::Chunks(&mut consume))
            .await
    }

    /// Stream a verified original to an asynchronous writer with backpressure.
    /// Keep the destination private until this returns successfully. Cancellation
    /// or an error can leave a partial file. The caller owns durable publication.
    pub async fn download_to_writer(
        &self,
        id: &BlobId,
        max_bytes: usize,
        writer: &mut (impl AsyncWrite + Unpin + Send),
    ) -> Result<BlobMeta> {
        self.transfer_original(id, max_bytes, Destination::Writer(writer))
            .await
    }

    async fn transfer_original(
        &self,
        id: &BlobId,
        max_bytes: usize,
        mut destination: Destination<'_>,
    ) -> Result<BlobMeta> {
        let (mut endpoint, mut response) = self.open_download(id, None).await?;
        let mut total = original_length(&response, max_bytes)?;
        let mut meta = parse_blob_meta_headers(id, &response.headers);
        let version = parse_profile_version_header(&response.headers);
        let idle = self.0.config.request_timeout;
        // A reframing proxy may omit the size. The sink still requires an
        // exact total, so only that case needs bounded staging in memory.
        let staging_limit = if max_bytes == usize::MAX {
            proto::DEFAULT_MAX_BLOB_UPLOAD_BYTES
        } else {
            max_bytes
        };
        let budget = transfer_budget(idle, total.unwrap_or(staging_limit) as u64);
        let mut digest = Sha256::new();
        let mut staged = BytesMut::new();
        let mut offset = 0;
        let mut retries = 0;
        timeout(budget, async {
            while total != Some(offset) {
                let failure = match response.next_chunk(idle).await {
                    Ok(Some(block)) => {
                        digest.update(&block);
                        if let Some(size) = total {
                            if block.len() > size - offset {
                                return Err(GatewayError::Codec(
                                    "blob exceeds its declared length".to_owned(),
                                ));
                            }
                            destination.deliver(&block, &mut offset, size).await?;
                        } else {
                            if block.len() > staging_limit - staged.len() {
                                return Err(GatewayError::PayloadTooLarge {
                                    max_bytes: staging_limit,
                                });
                            }
                            staged.extend_from_slice(&block);
                        }
                        continue;
                    }
                    Ok(None) if total.is_none() => break,
                    Ok(None) => GatewayError::Http {
                        status: 0,
                        message: "blob response ended early".to_owned(),
                    },
                    Err(failure) => failure,
                };
                if retries == MAX_BODY_RETRIES || !failure.is_retryable() {
                    return Err(failure);
                }
                retries += 1;
                self.try_alternate_endpoint(&endpoint).await;
                if offset == 0 {
                    digest = Sha256::new();
                    staged.clear();
                    (endpoint, response) = self.open_download(id, None).await?;
                    let next = original_length(&response, max_bytes)?;
                    if let (Some(previous), Some(current)) = (total, next)
                        && previous != current
                    {
                        return Err(GatewayError::Codec(
                            "restarted blob size changed".to_owned(),
                        ));
                    }
                    total = next;
                } else {
                    let size = total
                        .ok_or_else(|| GatewayError::Codec("missing resume length".to_owned()))?
                        as u64;
                    let start = offset as u64;
                    (endpoint, response) = self.open_download(id, Some((start, size - 1))).await?;
                    if validate_range(&response, start, size - 1)? != size {
                        return Err(GatewayError::Codec("resumed blob size changed".to_owned()));
                    }
                }
            }
            if BlobId::from_sha256(digest.finalize().into()) != *id {
                return Err(GatewayError::Codec(
                    "blob content address mismatch".to_owned(),
                ));
            }
            if total.is_none() {
                destination
                    .deliver(&staged, &mut offset, staged.len())
                    .await?;
            }
            if let Destination::Writer(writer) = destination {
                writer.flush().await?;
            }
            Ok(())
        })
        .await
        .map_err(|_| GatewayError::Timeout("blob transfer budget exhausted".to_owned()))??;
        meta.size_bytes = offset as u64;
        self.0.sync_identity_if_stale(version).await;
        Ok(meta)
    }

    // A body failure can follow a fast, healthy probe. Exclude that path
    // from this election only. A single endpoint can still recover in place.
    async fn try_alternate_endpoint(&self, failed: &str) {
        let pool = &self.0.endpoints;
        if pool.len() > 1 && pool.active_endpoint() == failed {
            let config = &self.0.config;
            let _ = pool
                .probe_and_select(
                    config.expected_machine_id.as_ref(),
                    config.connect_timeout,
                    Some(failed),
                )
                .await;
        }
    }

    /// Downloads the inclusive range and verifies its position and length.
    /// The caller assembling multiple ranges verifies the content address.
    pub async fn download_range(&self, id: &BlobId, start: u64, end: u64) -> Result<(Bytes, u64)> {
        if start > end {
            return Err(GatewayError::InvalidArgument(
                "invalid blob range".to_owned(),
            ));
        }
        let (_, response) = self.open_download(id, Some((start, end))).await?;
        let total = validate_range(&response, start, end)?;
        let length = usize::try_from(end.min(total - 1) - start + 1).map_err(|_| {
            GatewayError::PayloadTooLarge {
                max_bytes: usize::MAX,
            }
        })?;
        let version = parse_profile_version_header(&response.headers);
        let body = collect_download(response, length, self.0.config.request_timeout)
            .await?
            .body;
        if body.len() != length {
            return Err(GatewayError::Codec("incomplete blob range".to_owned()));
        }
        self.0.sync_identity_if_stale(version).await;
        Ok((body, total))
    }

    async fn open_download(
        &self,
        id: &BlobId,
        range: Option<(u64, u64)>,
    ) -> Result<(String, HttpResponseStream)> {
        super::validate_blob_id(id)?;
        let authorization = bearer_header_value(&self.0.config.token)?;
        self.0
            .run_http(HttpPolicy::AuthenticatedIdempotent, |base| {
                let authorization = authorization.clone();
                async move {
                    let mut request = HttpRequestSpec::get(format!("{PATH_BLOBS}/{id}"));
                    request.headers.insert(AUTHORIZATION, authorization);
                    request
                        .headers
                        .insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
                    if let Some((start, end)) = range {
                        let header = HeaderValue::from_str(&format!("bytes={start}-{end}"))
                            .map_err(|e| GatewayError::InvalidArgument(e.to_string()))?;
                        request.headers.insert(RANGE, header);
                    }
                    let response = self
                        .0
                        .open_authenticated_http(
                            &base,
                            request,
                            self.0.config.request_timeout,
                            MAX_TRANSFER,
                        )
                        .await?;
                    if !response.status.is_success() {
                        let data = timeout(
                            self.0.config.request_timeout,
                            response.collect(64 * 1024, self.0.config.request_timeout),
                        )
                        .await
                        .map_err(|_| {
                            GatewayError::Timeout("blob error response timed out".to_owned())
                        })??;
                        return Err(http_response_error(&data));
                    }
                    Ok((base, response))
                }
            })
            .await
    }
}

fn original_length(response: &HttpResponseStream, max_bytes: usize) -> Result<Option<usize>> {
    if response.status != StatusCode::OK || response.headers.contains_key(CONTENT_RANGE) {
        return Err(GatewayError::Codec(
            "expected an entire blob response".to_owned(),
        ));
    }
    if !response.headers.contains_key(CONTENT_LENGTH) {
        return Ok(None);
    }
    let size = content_length(&response.headers)?;
    let size = usize::try_from(size).map_err(|_| GatewayError::PayloadTooLarge { max_bytes })?;
    if size > max_bytes {
        return Err(GatewayError::PayloadTooLarge { max_bytes });
    }
    Ok(Some(size))
}

enum Destination<'a> {
    Chunks(&'a mut (dyn FnMut(BlobChunk<'_>) -> std::io::Result<()> + Send)),
    Writer(&'a mut (dyn AsyncWrite + Unpin + Send)),
}

impl Destination<'_> {
    async fn deliver(
        &mut self,
        block: &[u8],
        offset: &mut usize,
        total_bytes: usize,
    ) -> Result<()> {
        for bytes in block.chunks(256 * 1024) {
            match self {
                Self::Chunks(consume) => consume(BlobChunk {
                    offset: *offset,
                    total_bytes,
                    bytes,
                })?,
                Self::Writer(writer) => writer.write_all(bytes).await?,
            }
            *offset += bytes.len();
        }
        Ok(())
    }
}

fn content_length(headers: &HeaderMap) -> Result<u64> {
    header_str(headers, CONTENT_LENGTH)
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| GatewayError::Codec("missing blob length".to_owned()))
}

fn validate_range(response: &HttpResponseStream, start: u64, end: u64) -> Result<u64> {
    let range = header_str(&response.headers, CONTENT_RANGE).unwrap_or_default();
    let total = parse_content_range_total(range)
        .filter(|&size| size > start)
        .ok_or_else(|| GatewayError::Codec("invalid blob range total".to_owned()))?;
    let last = end.min(total - 1);
    if response.status != StatusCode::PARTIAL_CONTENT
        || range != format!("bytes {start}-{last}/{total}")
        || content_length(&response.headers)? != last - start + 1
    {
        return Err(GatewayError::Codec("unexpected blob range".to_owned()));
    }
    Ok(total)
}
