// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Open the authenticated response once. Failover before delivery is handled
//! by the endpoint selector. After delivery only an exact suffix may follow.

use std::time::Duration;

use bytes::{Bytes, BytesMut};
use futures_util::stream;
use http::header::{ACCEPT_ENCODING, AUTHORIZATION, CONTENT_LENGTH, CONTENT_RANGE, RANGE};
use http::{HeaderMap, HeaderValue, StatusCode};
use proto::BlobId;
use proto::event::BlobData;
use proto::store::BlobMeta;
use sha2::{Digest as _, Sha256};
use tokio::time::timeout;

use super::{BlobsApi, parse_blob_meta_headers};
use crate::client::transport::{HttpRequestSpec, HttpResponseData, HttpResponseStream};
use crate::client::{
    HttpPolicy, bearer_header_value, header_str, http_response_error, parse_profile_version_header,
};
use crate::error::{GatewayError, Result};
use crate::protocol::PATH_BLOBS;

const MAX_RESUMES: usize = 2;
pub(super) const MAX_TRANSFER: Duration = Duration::from_secs(3600);
const MIN_BYTES_PER_SECOND: u64 = 16 * 1024;

fn transfer_budget(idle: Duration, bytes: u64) -> Duration {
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
    timeout(
        transfer_budget(idle, size),
        response.collect(Some(limit), idle),
    )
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
    /// immediately. Callers must discard partial output on any failure.
    pub async fn download_to(
        &self,
        id: &BlobId,
        max_bytes: usize,
        mut consume: impl FnMut(BlobChunk<'_>) -> std::io::Result<()> + Send,
    ) -> Result<BlobMeta> {
        let mut response = self.open_download(id, None).await?;
        if response.status != StatusCode::OK || response.headers.contains_key(CONTENT_RANGE) {
            return Err(GatewayError::Codec(
                "expected an entire blob response".to_owned(),
            ));
        }
        let mut meta = parse_blob_meta_headers(id, &response.headers);
        let idle = self.0.config.request_timeout;
        let total = if response.headers.contains_key(CONTENT_LENGTH) {
            content_length(&response.headers)?
        } else {
            // Some proxies reframe responses as chunked. Bound the body before
            // giving the sink an exact total. Never guess a resume offset.
            let limit = max_bytes.min(proto::DEFAULT_MAX_BLOB_UPLOAD_BYTES);
            let buffered = collect_download(response, limit, idle).await?;
            meta.size_bytes = buffered.body.len() as u64;
            response = HttpResponseStream {
                status: buffered.status,
                headers: buffered.headers,
                body: Box::pin(stream::once(async move { Ok(buffered.body) })),
            };
            meta.size_bytes
        };
        if total > max_bytes as u64 {
            return Err(GatewayError::PayloadTooLarge { max_bytes });
        }
        let total_bytes =
            usize::try_from(total).map_err(|_| GatewayError::PayloadTooLarge { max_bytes })?;
        let version = parse_profile_version_header(&response.headers);
        let mut digest = Sha256::new();
        let mut offset = 0;
        let mut resumes = 0;
        timeout(transfer_budget(idle, total), async {
            while offset < total_bytes {
                let block = match response.next_chunk(idle).await {
                    Ok(Some(bytes)) => bytes,
                    result => {
                        let failure = result.err().unwrap_or_else(|| GatewayError::Http {
                            status: 0,
                            message: "blob response ended early".to_owned(),
                        });
                        if offset == 0 || resumes == MAX_RESUMES || !failure.is_retryable() {
                            return Err(failure);
                        }
                        resumes += 1;
                        let start = offset as u64;
                        response = self.open_download(id, Some((start, total - 1))).await?;
                        if validate_range(&response, start, total - 1)? != total {
                            return Err(GatewayError::Codec(
                                "resumed blob size changed".to_owned(),
                            ));
                        }
                        continue;
                    }
                };
                if block.len() > total_bytes - offset {
                    return Err(GatewayError::Codec(
                        "blob exceeds its declared length".to_owned(),
                    ));
                }
                for bytes in block.chunks(256 * 1024) {
                    digest.update(bytes);
                    consume(BlobChunk {
                        offset,
                        total_bytes,
                        bytes,
                    })?;
                    offset += bytes.len();
                }
            }
            if BlobId::from_sha256(digest.finalize().into()) != *id {
                return Err(GatewayError::Codec(
                    "blob content address mismatch".to_owned(),
                ));
            }
            Ok(())
        })
        .await
        .map_err(|_| GatewayError::Timeout("blob transfer budget exhausted".to_owned()))??;
        self.0.sync_identity_if_stale(version).await;
        Ok(meta)
    }

    /// Downloads the inclusive range and verifies its position and length.
    /// The caller assembling multiple ranges verifies the content address.
    pub async fn download_range(&self, id: &BlobId, start: u64, end: u64) -> Result<(Bytes, u64)> {
        if start > end {
            return Err(GatewayError::InvalidArgument(
                "invalid blob range".to_owned(),
            ));
        }
        let response = self.open_download(id, Some((start, end))).await?;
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
    ) -> Result<HttpResponseStream> {
        let authorization = bearer_header_value(&self.0.config.token)?;
        self.0
            .run_http(HttpPolicy::AuthenticatedIdempotent, |transport, base| {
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
                    let response = transport.open_http(&base, request, MAX_TRANSFER).await?;
                    self.0
                        .verify_response_machine_id(response.status, &response.headers)?;
                    if !response.status.is_success() {
                        let data = timeout(
                            self.0.config.request_timeout,
                            response.collect(Some(64 * 1024), self.0.config.request_timeout),
                        )
                        .await
                        .map_err(|_| {
                            GatewayError::Timeout("blob error response timed out".to_owned())
                        })??;
                        return Err(http_response_error(&data));
                    }
                    Ok(response)
                }
            })
            .await
    }
}

fn content_length(headers: &HeaderMap) -> Result<u64> {
    header_str(headers, CONTENT_LENGTH)
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| GatewayError::Codec("missing blob length".to_owned()))
}

fn validate_range(response: &HttpResponseStream, start: u64, end: u64) -> Result<u64> {
    let range = header_str(&response.headers, CONTENT_RANGE).unwrap_or_default();
    let total = range
        .rsplit_once('/')
        .and_then(|(_, size)| size.parse::<u64>().ok())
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
