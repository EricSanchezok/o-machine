// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Minimal-token, timeout-bounded live connectivity probe shared across CLI onboarding and
//! operator diagnostics (`OracleRouter::probe_model`).

use std::time::Duration;

use async_trait::async_trait;
use kernel::oracle::{Context, FinishReason, InferRequest};
use kernel::store::{BlobMeta, BlobStore};
use kernel::{CancelToken, KernelError, OracleErrorKind, StoreErrorKind};
use proto::BlobId;
use proto::event::{BlobData, EventKind, Part};
pub use proto::oracle::ProbeReport;
use proto::oracle::RetryPolicy;

use crate::router::OracleRouter;

/// Default end-to-end timeout for a live upstream model connectivity probe (`15s`).
pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(15);

const PROBE_PROMPT: &str = "Reply with OK.";
const PROBE_MAX_TOKENS: u32 = 32;
const MAX_REPLY_PREVIEW_CHARS: usize = 64;

impl OracleRouter {
    /// Sends a minimal streaming completion probe to `model` (route alias, `<provider>/<model>`,
    /// or bare model ID) bounded by `timeout` to verify endpoint reachability, credentials, and
    /// model routing across all supported wire protocols.
    pub async fn probe_model(&self, model: &str, timeout: Duration) -> kernel::Result<ProbeReport> {
        let cancel = CancelToken::new();
        self.probe_model_with_cancel(model, timeout, &cancel).await
    }

    /// Sends a minimal streaming completion probe to `model`, aborting promptly if either
    /// `timeout` expires or `cancel` fires (e.g. HTTP client disconnect or server shutdown).
    pub async fn probe_model_with_cancel(
        &self,
        model: &str,
        timeout: Duration,
        cancel: &CancelToken,
    ) -> kernel::Result<ProbeReport> {
        let trimmed = model.trim();
        if trimmed.is_empty() {
            return Err(KernelError::InvalidArgument(
                "probe model identifier must not be empty".to_owned(),
            ));
        }
        if timeout.is_zero() {
            return Err(KernelError::InvalidArgument(
                "probe timeout must be greater than zero".to_owned(),
            ));
        }
        if cancel.is_cancelled() {
            return Err(KernelError::Cancelled);
        }

        let context = Context {
            system: Vec::new(),
            items: vec![EventKind::User {
                parts: vec![Part::text(PROBE_PROMPT)],
            }],
        };
        let req = InferRequest {
            model: trimmed,
            context: &context,
            capabilities: &[],
            temperature: None,
            max_tokens: Some(PROBE_MAX_TOKENS),
            reasoning_effort: None,
            extra: None,
        };
        let child_cancel = cancel.child();
        let blobs = NullBlobStore;

        let res = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                child_cancel.cancel();
                return Err(KernelError::Cancelled);
            }
            timed = tokio::time::timeout(
                timeout,
                self.infer_with_retry_policy(
                    req,
                    &blobs,
                    &child_cancel,
                    &|_| {},
                    Some(RetryPolicy::disabled()),
                ),
            ) => {
                if let Ok(inner) = timed {
                    inner
                } else {
                    child_cancel.cancel();
                    return Err(KernelError::oracle(
                        OracleErrorKind::Timeout,
                        format!(
                            "model probe for '{trimmed}' timed out after {}s",
                            timeout.as_secs()
                        ),
                    ));
                }
            }
        };
        let outcome = res?;
        if cancel.is_cancelled() || outcome.finish_reason == FinishReason::Cancelled {
            return Err(KernelError::Cancelled);
        }

        let visible: String = outcome
            .turn
            .parts
            .iter()
            .filter_map(Part::as_text)
            .collect::<Vec<_>>()
            .join(" ");
        let reply_preview = compact_preview(&visible);

        Ok(ProbeReport {
            provider: outcome.usage.vendor,
            model: outcome.usage.model,
            ttft_ms: outcome.usage.ttft_ms,
            latency_ms: outcome.usage.latency_ms,
            reply_preview,
        })
    }
}

fn compact_preview(raw: &str) -> String {
    let single_line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = single_line.chars();
    let preview: String = chars.by_ref().take(MAX_REPLY_PREVIEW_CHARS).collect();
    if chars.next().is_some() {
        format!("{preview}…")
    } else {
        preview
    }
}

struct NullBlobStore;

#[async_trait]
impl BlobStore for NullBlobStore {
    async fn put(&self, _data: BlobData) -> kernel::Result<BlobId> {
        Err(KernelError::store(
            StoreErrorKind::Unavailable,
            "blob storage is disabled during connectivity probes",
        ))
    }

    async fn begin_put(
        &self,
        _mime: String,
        _name: Option<String>,
        _max_bytes: u64,
    ) -> kernel::Result<Box<dyn kernel::store::BlobWriter>> {
        Err(KernelError::store(
            StoreErrorKind::Unavailable,
            "blob storage is disabled during connectivity probes",
        ))
    }

    async fn get(&self, id: &BlobId) -> kernel::Result<BlobData> {
        Err(KernelError::BlobNotFound(id.clone()))
    }

    async fn head(&self, id: &BlobId) -> kernel::Result<BlobMeta> {
        Err(KernelError::BlobNotFound(id.clone()))
    }

    async fn pin(&self, _owner: &str, _ids: &[BlobId]) -> kernel::Result<()> {
        Ok(())
    }

    async fn unpin(&self, _owner: &str, _ids: &[BlobId]) -> kernel::Result<u64> {
        Ok(0)
    }

    async fn clear_pins(&self, _owner: &str) -> kernel::Result<u64> {
        Ok(0)
    }

    async fn clear_pins_by_prefix(&self, _owner_prefix: &str) -> kernel::Result<u64> {
        Ok(0)
    }

    async fn delete_unpinned(&self, _id: &BlobId) -> kernel::Result<bool> {
        Ok(false)
    }

    async fn sweep_expired(&self, _cutoff_ms: i64) -> kernel::Result<u64> {
        Ok(0)
    }
}
