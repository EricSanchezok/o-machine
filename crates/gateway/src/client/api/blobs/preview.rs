// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A preview response is never stored under the address of the original.

use http::StatusCode;
use http::header::{AUTHORIZATION, CONTENT_TYPE, ETAG};
use proto::{BlobId, event::BlobData, store::BlobMeta};

use super::{
    BlobsApi,
    download::{MAX_TRANSFER, collect_download},
};
use crate::client::transport::HttpRequestSpec;
use crate::client::{
    HttpPolicy, bearer_header_value, check_http_response, header_str, parse_profile_version_header,
};
use crate::error::{GatewayError, Result};
use crate::protocol::{
    BLOB_PREVIEW_VERSION, BlobPreview, HEADER_BLOB_PREVIEW, HEADER_BLOB_PREVIEWS,
    HEADER_BLOB_SOURCE, PATH_BLOBS,
};

/// The original metadata and the capability advertised by its authenticated HEAD.
pub struct BlobInspection {
    /// Original type and length, independent of derived sizes.
    pub metadata: BlobMeta,
    /// The endpoint supports versioned, separately addressed preview responses.
    pub supports_previews: bool,
}

impl BlobsApi<'_> {
    /// Fetch a bounded derivative from a server advertising previews. Unsupported
    /// source formats produce no image. Never fall back to the original here.
    pub async fn download_preview(
        &self,
        id: &BlobId,
        kind: BlobPreview,
    ) -> Result<Option<BlobData>> {
        if !proto::id::is_valid_sha256_digest(id.as_str()) {
            return Err(GatewayError::InvalidArgument(
                "invalid preview source".to_owned(),
            ));
        }
        let authorization = bearer_header_value(&self.0.config.token)?;
        let (image, version) = self
            .0
            .run_http(HttpPolicy::AuthenticatedIdempotent, |transport, base| {
                let authorization = authorization.clone();
                async move {
                    let mut req = HttpRequestSpec::get(format!(
                        "{PATH_BLOBS}/{id}/previews/{}",
                        kind.as_str()
                    ));
                    req.headers.insert(AUTHORIZATION, authorization);
                    let response = transport.open_http(&base, req, MAX_TRANSFER).await?;
                    self.0
                        .verify_response_machine_id(response.status, &response.headers)?;
                    let version = parse_profile_version_header(&response.headers);
                    let response =
                        collect_download(response, kind.max_bytes(), self.0.config.request_timeout)
                            .await?;
                    let response = check_http_response(response)?;
                    if response.status == StatusCode::NO_CONTENT {
                        return Ok((None, version));
                    }
                    let headers = &response.headers;
                    let mime = header_str(headers, CONTENT_TYPE).unwrap_or_default();
                    let digest = format!("\"{}\"", BlobId::from_content(&response.body));
                    if response.status != StatusCode::OK
                        || response.body.is_empty()
                        || !matches!(mime, "image/png" | "image/jpeg")
                        || header_str(headers, HEADER_BLOB_PREVIEWS) != Some(BLOB_PREVIEW_VERSION)
                        || header_str(headers, HEADER_BLOB_PREVIEW) != Some(kind.as_str())
                        || header_str(headers, HEADER_BLOB_SOURCE) != Some(id.as_str())
                        || header_str(headers, ETAG) != Some(digest.as_str())
                    {
                        return Err(GatewayError::Codec(
                            "invalid blob preview response".to_owned(),
                        ));
                    }
                    Ok((Some(BlobData::new(mime, None, response.body)), version))
                }
            })
            .await?;
        self.0.sync_identity_if_stale(version).await;
        Ok(image)
    }
}
