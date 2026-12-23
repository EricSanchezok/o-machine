// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Raw binary Blob Plane HTTP endpoints (`POST /v1/blobs`, `HEAD /v1/blobs/{id}`,
//! `GET /v1/blobs/{id}`) with `If-None-Match` (`304`), RFC 9110 `Range` (`206` / `416`),
//! and `Cache-Control: immutable` for zero-Base64 content-addressed media transport.

pub(super) mod previews;

use std::borrow::Cow;
use std::io;
use std::sync::Arc;

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::header::{
    ACCEPT_RANGES, AUTHORIZATION, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH,
    CONTENT_RANGE, CONTENT_SECURITY_POLICY, CONTENT_TYPE, ETAG, IF_NONE_MATCH, RANGE,
    REFERRER_POLICY, VARY, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::{StreamExt as _, stream};
use kernel::Kernel;
use kernel::gateway::BlobAccessGrant;
use kernel::store::BlobMeta;
use proto::BlobId;
use proto::control::BlobDisposition;
use serde::Deserialize;
use serde_json::json;

use super::auth::{error_response, extract_http_bearer, map_kernel_error};
use super::{MaybePeerIp, ServerState};
use crate::error::GatewayError;
use crate::protocol::{
    ByteRange, HEADER_BLOB_NAME, HEADER_BLOB_PINNED, format_attachment_content_disposition,
    percent_decode_utf8, percent_encode_utf8, sanitize_header_filename,
};

const IMMUTABLE_CACHE_CONTROL: &str = "private, max-age=31536000, immutable";
const BLOB_SANDBOX_CSP: &str = "default-src 'none'; sandbox";
const BLOB_STREAM_CHUNK_BYTES: usize = 256 * 1024;

#[derive(Debug, Default, Deserialize)]
pub(super) struct UploadQuery {
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct DownloadQuery {
    #[serde(default)]
    ticket: Option<String>,
}

fn authenticate_and_authorize_blob_read(
    state: &ServerState,
    peer_ip: Option<std::net::IpAddr>,
    headers: &HeaderMap,
    raw_id: &str,
    ticket: Option<&str>,
) -> std::result::Result<(BlobId, BlobAccessGrant, Option<BlobDisposition>), Response> {
    if headers.contains_key(AUTHORIZATION) {
        let grant = authenticate_and_authorize_blob(state, peer_ip, headers)?;
        let id = BlobId::new(raw_id)
            .map_err(|err| error_response(&GatewayError::InvalidArgument(err.to_string())))?;
        return Ok((id, grant, None));
    }
    let client_ip = state.resolve_client_ip(peer_ip, headers);
    if let Err(err) = state.check_auth_allowed(client_ip) {
        return Err(error_response(&err));
    }
    let Some(raw_ticket) = ticket.map(str::trim).filter(|s| !s.is_empty()) else {
        state.record_auth_failure(client_ip);
        return Err(error_response(&GatewayError::Unauthorized(
            "missing Authorization bearer token or blob download ticket".to_owned(),
        )));
    };
    let id = BlobId::new(raw_id)
        .map_err(|err| error_response(&GatewayError::InvalidArgument(err.to_string())))?;
    match state.kernel.gateway().verify_blob_ticket(raw_ticket, &id) {
        Ok((grant, disposition)) => Ok((id, grant, Some(disposition))),
        Err(err) => {
            state.record_auth_failure(client_ip);
            Err(error_response(&map_kernel_error(&err)))
        }
    }
}

fn authenticate_and_authorize_blob(
    state: &ServerState,
    peer_ip: Option<std::net::IpAddr>,
    headers: &HeaderMap,
) -> std::result::Result<BlobAccessGrant, Response> {
    let client_ip = state.resolve_client_ip(peer_ip, headers);
    if let Err(err) = state.check_auth_allowed(client_ip) {
        return Err(error_response(&err));
    }
    let token = match extract_http_bearer(headers) {
        Ok(token) => token,
        Err(err) => {
            state.record_auth_failure(client_ip);
            return Err(error_response(&err));
        }
    };
    let auth = match state.kernel.gateway().authenticate_with_revocation(&token) {
        Ok(auth) => auth,
        Err(err) => {
            state.record_auth_failure(client_ip);
            return Err(error_response(&map_kernel_error(&err)));
        }
    };
    state
        .kernel
        .gateway()
        .authorize_blob(&auth)
        .map_err(|err| error_response(&GatewayError::Forbidden(err.to_string())))
}

pub(super) async fn handle_upload(
    State(state): State<ServerState>,
    MaybePeerIp(peer_ip): MaybePeerIp,
    headers: HeaderMap,
    Query(query): Query<UploadQuery>,
    body: Body,
) -> Response {
    let grant = match authenticate_and_authorize_blob(&state, peer_ip, &headers) {
        Ok(grant) => grant,
        Err(resp) => return resp,
    };
    let max_bytes = state.config.max_blob_upload_bytes;
    let max_bytes_u64 = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    if let Some(cl) = headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        && cl > max_bytes_u64
    {
        return error_response(&GatewayError::PayloadTooLarge { max_bytes });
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
        .map(percent_decode_utf8)
        .and_then(|decoded| sanitize_header_filename(&decoded))
        .or_else(|| query.name.as_deref().and_then(sanitize_header_filename));

    let mut writer = match state
        .kernel
        .gateway()
        .begin_upload_blob_granted(&grant, mime, name, max_bytes_u64)
        .await
    {
        Ok(writer) => writer,
        Err(err) => return error_response(&map_kernel_error(&err)),
    };

    let mut data_stream = body.into_data_stream();
    let mut written: usize = 0;
    while let Some(next_chunk) = data_stream.next().await {
        let chunk = match next_chunk {
            Ok(chunk) => chunk,
            Err(err) => {
                return error_response(&GatewayError::Io(io::Error::other(format!(
                    "failed to read blob upload stream: {err}"
                ))));
            }
        };
        let Some(next_total) = written.checked_add(chunk.len()) else {
            return error_response(&GatewayError::PayloadTooLarge { max_bytes });
        };
        if next_total > max_bytes {
            return error_response(&GatewayError::PayloadTooLarge { max_bytes });
        }
        if let Err(err) = state.kernel.gateway().check_blob_grant_active(&grant) {
            return error_response(&map_kernel_error(&err));
        }
        if let Err(err) = writer.write_chunk(chunk).await {
            return error_response(&map_kernel_error(&err));
        }
        written = next_total;
    }

    if let Err(err) = state.kernel.gateway().check_blob_grant_active(&grant) {
        return error_response(&map_kernel_error(&err));
    }
    match writer.finish().await {
        Ok(meta) => {
            let mut resp = (
                StatusCode::CREATED,
                Json(json!({
                    "id": meta.id,
                    "mime": meta.mime,
                    "name": meta.name,
                    "size_bytes": meta.size_bytes,
                })),
            )
                .into_response();
            resp.headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            resp
        }
        Err(err) => error_response(&map_kernel_error(&err)),
    }
}

pub(super) async fn handle_head(
    State(state): State<ServerState>,
    MaybePeerIp(peer_ip): MaybePeerIp,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
    Query(query): Query<DownloadQuery>,
) -> Response {
    let (id, grant, ticket_disposition) = match authenticate_and_authorize_blob_read(
        &state,
        peer_ip,
        &headers,
        &raw_id,
        query.ticket.as_deref(),
    ) {
        Ok(res) => res,
        Err(resp) => return resp,
    };

    let meta = match state.kernel.gateway().head_blob_granted(&grant, &id).await {
        Ok(meta) => meta,
        Err(err) => return error_response(&map_kernel_error(&err)),
    };

    let mut resp = StatusCode::OK.into_response();
    resp.headers_mut().insert(
        crate::protocol::HEADER_BLOB_PREVIEW_VERSION,
        HeaderValue::from_static(crate::protocol::BLOB_PREVIEW_VERSION),
    );
    apply_blob_headers(
        resp.headers_mut(),
        &meta,
        meta.size_bytes,
        ticket_disposition,
    );
    resp
}

pub(super) async fn handle_download(
    State(state): State<ServerState>,
    MaybePeerIp(peer_ip): MaybePeerIp,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
    Query(query): Query<DownloadQuery>,
) -> Response {
    let (id, grant, ticket_disposition) = match authenticate_and_authorize_blob_read(
        &state,
        peer_ip,
        &headers,
        &raw_id,
        query.ticket.as_deref(),
    ) {
        Ok(res) => res,
        Err(resp) => return resp,
    };

    let meta = match state.kernel.gateway().head_blob_granted(&grant, &id).await {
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
        apply_cache_headers(
            resp.headers_mut(),
            &etag,
            meta.pinned,
            ticket_disposition.is_some(),
        );
        return resp;
    }

    if let Some(range_raw) = headers.get(RANGE).and_then(|v| v.to_str().ok()) {
        let range = match ByteRange::parse(range_raw, meta.size_bytes) {
            Ok(r) => r,
            Err(err) => return error_response(&err),
        };
        let content_len = range.len();
        let body = stream_blob_range(
            Arc::clone(&state.kernel),
            grant,
            id,
            range.start,
            content_len,
        );
        let mut resp = (StatusCode::PARTIAL_CONTENT, body).into_response();
        apply_blob_headers(resp.headers_mut(), &meta, content_len, ticket_disposition);
        if let Ok(cr) = HeaderValue::from_str(&format!(
            "bytes {}-{}/{}",
            range.start, range.end, meta.size_bytes
        )) {
            resp.headers_mut().insert(CONTENT_RANGE, cr);
        }
        return resp;
    }

    let body = stream_blob_range(Arc::clone(&state.kernel), grant, id, 0, meta.size_bytes);
    let mut resp = (StatusCode::OK, body).into_response();
    apply_blob_headers(
        resp.headers_mut(),
        &meta,
        meta.size_bytes,
        ticket_disposition,
    );
    resp
}

fn stream_blob_range(
    kernel: Arc<Kernel>,
    grant: BlobAccessGrant,
    id: BlobId,
    start: u64,
    total_len: u64,
) -> Body {
    let s = stream::unfold(
        (kernel, grant, id, start, total_len),
        |(kernel, grant, id, offset, remaining)| async move {
            if remaining == 0 {
                return None;
            }
            let to_read = usize::try_from(remaining)
                .unwrap_or(BLOB_STREAM_CHUNK_BYTES)
                .min(BLOB_STREAM_CHUNK_BYTES);
            match kernel
                .gateway()
                .download_blob_range_granted(&grant, &id, offset, to_read)
                .await
            {
                Ok(chunk) if chunk.is_empty() => None,
                Ok(chunk) => {
                    let read_len = u64::try_from(chunk.len()).unwrap_or(remaining);
                    let next_offset = offset.saturating_add(read_len);
                    let next_rem = remaining.saturating_sub(read_len);
                    Some((
                        Ok::<_, io::Error>(chunk),
                        (kernel, grant, id, next_offset, next_rem),
                    ))
                }
                Err(err) => Some((
                    Err(io::Error::other(err.to_string())),
                    (kernel, grant, id, offset, 0),
                )),
            }
        },
    );
    Body::from_stream(s)
}

fn format_blob_content_type(mime: &str) -> Cow<'_, str> {
    let trimmed = mime.trim();
    let is_text = trimmed
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("text/"));
    let has_charset = trimmed.to_ascii_lowercase().contains("charset=");
    if is_text && !has_charset {
        Cow::Owned(format!("{trimmed}; charset=utf-8"))
    } else {
        Cow::Borrowed(trimmed)
    }
}

fn apply_blob_headers(
    headers: &mut HeaderMap,
    meta: &BlobMeta,
    content_len: u64,
    ticket_disposition: Option<BlobDisposition>,
) {
    let content_type = format_blob_content_type(&meta.mime);
    if let Ok(ct) = HeaderValue::from_str(&content_type) {
        headers.insert(CONTENT_TYPE, ct);
    }
    if let Ok(cl) = HeaderValue::from_str(&content_len.to_string()) {
        headers.insert(CONTENT_LENGTH, cl);
    }
    headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    let sanitized_name = meta.name.as_deref().and_then(sanitize_header_filename);
    if let Some(ref name) = sanitized_name
        && let Ok(val) = HeaderValue::from_str(&percent_encode_utf8(name))
    {
        headers.insert(HeaderName::from_static(HEADER_BLOB_NAME), val);
    }
    if ticket_disposition == Some(BlobDisposition::Attachment) {
        let cd = sanitized_name.as_deref().map_or_else(
            || "attachment".to_owned(),
            format_attachment_content_disposition,
        );
        if let Ok(val) = HeaderValue::from_str(&cd) {
            headers.insert(CONTENT_DISPOSITION, val);
        }
    }
    let etag = format!("\"{}\"", meta.id);
    apply_cache_headers(headers, &etag, meta.pinned, ticket_disposition.is_some());
}

fn apply_cache_headers(headers: &mut HeaderMap, etag: &str, pinned: bool, is_ticketed: bool) {
    if let Ok(val) = HeaderValue::from_str(etag) {
        headers.insert(ETAG, val);
    }
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static(IMMUTABLE_CACHE_CONTROL),
    );
    headers.insert(VARY, HeaderValue::from_static("Authorization"));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(
        CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(BLOB_SANDBOX_CSP),
    );
    if is_ticketed {
        headers.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    }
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
