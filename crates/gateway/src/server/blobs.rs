// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Raw binary Blob Plane HTTP endpoints (`POST /v1/blobs`, `HEAD /v1/blobs/{id}`,
//! `GET /v1/blobs/{id}`) with `If-None-Match` (`304`), RFC 9110 `Range` (`206` / `416`),
//! and `Cache-Control: immutable` for zero-Base64 content-addressed media transport.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::header::{
    ACCEPT_RANGES, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, ETAG, IF_NONE_MATCH,
    RANGE,
};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use kernel::store::BlobMeta;
use proto::BlobId;
use proto::event::BlobData;
use serde::Deserialize;
use serde_json::json;

use super::ServerState;
use super::auth::{error_response, extract_http_bearer, map_kernel_error};
use crate::error::GatewayError;
use crate::protocol::{ByteRange, HEADER_BLOB_NAME, HEADER_BLOB_PINNED, sanitize_header_filename};

const IMMUTABLE_CACHE_CONTROL: &str = "public, max-age=31536000, immutable";

#[derive(Debug, Default, Deserialize)]
pub(super) struct UploadQuery {
    #[serde(default)]
    name: Option<String>,
}

pub(super) async fn handle_upload(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Query(query): Query<UploadQuery>,
    body: Bytes,
) -> Response {
    let token = match extract_http_bearer(&headers) {
        Ok(token) => token,
        Err(err) => return error_response(&err),
    };
    if body.len() > state.config.max_blob_upload_bytes {
        return error_response(&GatewayError::PayloadTooLarge {
            max_bytes: state.config.max_blob_upload_bytes,
        });
    }

    let mime = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("application/octet-stream")
        .to_owned();
    let name = headers
        .get(HEADER_BLOB_NAME)
        .and_then(|v| v.to_str().ok())
        .or(query.name.as_deref())
        .and_then(sanitize_header_filename);
    let size_bytes = u64::try_from(body.len()).unwrap_or(u64::MAX);

    let data = BlobData::new(mime.clone(), name.clone(), body);
    match state.kernel.gateway().upload_blob(&token, data).await {
        Ok(id) => (
            StatusCode::CREATED,
            Json(json!({
                "id": id,
                "mime": mime,
                "name": name,
                "size_bytes": size_bytes,
            })),
        )
            .into_response(),
        Err(err) => error_response(&map_kernel_error(&err)),
    }
}

pub(super) async fn handle_head(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
) -> Response {
    let token = match extract_http_bearer(&headers) {
        Ok(token) => token,
        Err(err) => return error_response(&err),
    };
    let id = match BlobId::new(&raw_id) {
        Ok(id) => id,
        Err(err) => return error_response(&GatewayError::InvalidArgument(err.to_string())),
    };

    let meta = match state.kernel.gateway().head_blob(&token, &id).await {
        Ok(meta) => meta,
        Err(err) => return error_response(&map_kernel_error(&err)),
    };

    let mut resp = StatusCode::OK.into_response();
    apply_blob_headers(resp.headers_mut(), &meta, meta.size_bytes);
    resp
}

pub(super) async fn handle_download(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
) -> Response {
    let token = match extract_http_bearer(&headers) {
        Ok(token) => token,
        Err(err) => return error_response(&err),
    };
    let id = match BlobId::new(&raw_id) {
        Ok(id) => id,
        Err(err) => return error_response(&GatewayError::InvalidArgument(err.to_string())),
    };

    let meta = match state.kernel.gateway().head_blob(&token, &id).await {
        Ok(meta) => meta,
        Err(err) => return error_response(&map_kernel_error(&err)),
    };

    let etag = format!("\"{}\"", meta.id);
    if headers
        .get(IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|val| etag_matches(val, &etag))
    {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        apply_cache_headers(resp.headers_mut(), &etag, meta.pinned);
        return resp;
    }

    if let Some(range_raw) = headers.get(RANGE).and_then(|v| v.to_str().ok()) {
        let range = match ByteRange::parse(range_raw, meta.size_bytes) {
            Ok(r) => r,
            Err(err) => return error_response(&err),
        };
        let len = usize::try_from(range.len()).unwrap_or(usize::MAX);
        let slice = match state
            .kernel
            .gateway()
            .download_blob_range(&token, &id, range.start, len)
            .await
        {
            Ok(bytes) => bytes,
            Err(err) => return error_response(&map_kernel_error(&err)),
        };
        let actual_len = u64::try_from(slice.len()).unwrap_or(u64::MAX);
        let mut resp = (StatusCode::PARTIAL_CONTENT, slice).into_response();
        apply_blob_headers(resp.headers_mut(), &meta, actual_len);
        if let Ok(cr) = HeaderValue::from_str(&format!(
            "bytes {}-{}/{}",
            range.start, range.end, meta.size_bytes
        )) {
            resp.headers_mut().insert(CONTENT_RANGE, cr);
        }
        return resp;
    }

    let data = match state.kernel.gateway().download_blob(&token, &id).await {
        Ok(data) => data,
        Err(err) => return error_response(&map_kernel_error(&err)),
    };
    let actual_len = u64::try_from(data.bytes.len()).unwrap_or(u64::MAX);
    let mut resp = (StatusCode::OK, data.bytes).into_response();
    apply_blob_headers(resp.headers_mut(), &meta, actual_len);
    resp
}

fn apply_blob_headers(headers: &mut HeaderMap, meta: &BlobMeta, content_len: u64) {
    if let Ok(ct) = HeaderValue::from_str(&meta.mime) {
        headers.insert(CONTENT_TYPE, ct);
    }
    if let Ok(cl) = HeaderValue::from_str(&content_len.to_string()) {
        headers.insert(CONTENT_LENGTH, cl);
    }
    headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Some(name) = meta.name.as_deref().and_then(sanitize_header_filename)
        && let Ok(val) = HeaderValue::from_str(&name)
    {
        headers.insert(HeaderName::from_static(HEADER_BLOB_NAME), val);
    }
    let etag = format!("\"{}\"", meta.id);
    apply_cache_headers(headers, &etag, meta.pinned);
}

fn apply_cache_headers(headers: &mut HeaderMap, etag: &str, pinned: bool) {
    if let Ok(val) = HeaderValue::from_str(etag) {
        headers.insert(ETAG, val);
    }
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static(IMMUTABLE_CACHE_CONTROL),
    );
    headers.insert(
        HeaderName::from_static(HEADER_BLOB_PINNED),
        HeaderValue::from_static(if pinned { "true" } else { "false" }),
    );
}

fn etag_matches(if_none_match: &str, expected: &str) -> bool {
    if_none_match.split(',').any(|part| {
        let trimmed = part.trim();
        let cleaned = trimmed.strip_prefix("W/").unwrap_or(trimmed);
        cleaned == "*" || cleaned == expected
    })
}
