// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Correlated Body RPCs (`body.sense`, `body.invoke_tool`), per-Body OMBF binary media frame
//! caching, and O-Machine `/v1/blobs` bridging with `(body_id, connection_id)` ownership checks.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use bytes::Bytes;
use proto::event::Part;
use proto::{BlobId, CapabilityOutput, Value};
use sdk::CancelToken;
use tokio::sync::{mpsc, oneshot};
use tracing::warn;

use crate::blob_bridge::UploadedBlob;
use crate::body::registry::BodyRegistry;
use crate::body::transport::frame::DecodedMediaFrame;
use crate::contract::{
    BodyBlobAttachment, BodyInvokeToolCommand, BodyPerceptionFrame, BodySenseRequest,
    BodyToolCancelCommand, BodyToolPart, BodyToolProgress, BodyToolResult, CerebellumMediaFrame,
    DEFAULT_TOOL_BLOB_INPUT_MAX_BYTES, EmbodiedError, MAX_TOOL_BLOB_INPUT_BYTES,
    MAX_TOTAL_TOOL_BLOB_INPUT_BYTES, MediaFrameRef, Result, mime_matches_allowlist,
    sanitize_untrusted_text, wrap_untrusted_body_telemetry,
};

const MAX_CACHED_MEDIA_FRAMES_PER_BODY: usize = 32;
const DEFAULT_SENSE_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_TOOL_TIMEOUT_MS: u64 = 60_000;
const MAX_TOOL_PART_OUTPUT_BYTES: usize = 512 * 1024;

static NEXT_REQ_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_req_id(prefix: &str) -> String {
    let n = NEXT_REQ_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}_{n}")
}

/// Callback invoked for `body.tool_progress` notifications during an active `body.invoke_tool`.
pub(crate) type ToolProgressSender = mpsc::UnboundedSender<Option<String>>;

pub(super) struct PendingSenseCall {
    pub(super) body_id: String,
    pub(super) connection_id: u64,
    pub(super) tx: oneshot::Sender<BodyPerceptionFrame>,
}

pub(super) struct PendingToolCall {
    pub(super) body_id: String,
    pub(super) connection_id: u64,
    pub(super) tx: oneshot::Sender<BodyToolResult>,
    pub(super) progress_tx: Option<ToolProgressSender>,
}

impl BodyRegistry {
    /// Records a decoded zero-Base64 `OMBF` binary frame in the Body's bounded media cache.
    pub(crate) fn store_media_frame(&self, body_id: &str, frame: DecodedMediaFrame) {
        let mut map = self
            .media_frames
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let ring = map.entry(body_id.to_owned()).or_default();
        if ring.len() >= MAX_CACHED_MEDIA_FRAMES_PER_BODY {
            ring.pop_front();
        }
        ring.push_back(frame);
    }

    /// Looks up a cached binary `OMBF` frame by `(body_id, frame_id)`.
    #[must_use]
    pub(crate) fn take_or_get_media_frame(
        &self,
        body_id: &str,
        frame_id: &str,
    ) -> Option<DecodedMediaFrame> {
        let map = self
            .media_frames
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.get(body_id)?
            .iter()
            .rev()
            .find(|f| f.header.frame_id == frame_id)
            .cloned()
    }

    /// Resolves `MediaFrameRef` entries into base64-encoded [`CerebellumMediaFrame`]s for remote
    /// vision-capable Cerebellums.
    #[must_use]
    pub(crate) fn resolve_cerebellum_frames(
        &self,
        body_id: &str,
        refs: &[MediaFrameRef],
    ) -> Vec<CerebellumMediaFrame> {
        let mut out = Vec::new();
        for fref in refs {
            if let Some(ref b64) = fref.data_base64 {
                out.push(CerebellumMediaFrame {
                    stream_id: fref.stream_id.clone(),
                    mime: fref.mime.clone(),
                    width: fref.width,
                    height: fref.height,
                    data_base64: b64.clone(),
                });
            } else if let Some(decoded) = self.take_or_get_media_frame(body_id, &fref.frame_id) {
                out.push(CerebellumMediaFrame {
                    stream_id: fref.stream_id.clone(),
                    mime: decoded.header.mime,
                    width: decoded.header.width.or(fref.width),
                    height: decoded.header.height.or(fref.height),
                    data_base64: BASE64_STANDARD.encode(&decoded.payload),
                });
            }
        }
        out
    }

    /// Uploads a referenced `MediaFrameRef` (binary `OMBF` cache or inline base64) to `/v1/blobs`
    /// and returns `(UploadedBlob, width, height)` for shared use by Bot `observe` and client `body.sense`.
    pub(crate) async fn upload_media_ref_to_blob(
        &self,
        body_id: &str,
        fref: &MediaFrameRef,
        cancel: &CancelToken,
    ) -> Result<(UploadedBlob, Option<u32>, Option<u32>)> {
        let (bytes, mime, width, height) =
            if let Some(decoded) = self.take_or_get_media_frame(body_id, &fref.frame_id) {
                (
                    decoded.payload,
                    decoded.header.mime,
                    decoded.header.width.or(fref.width),
                    decoded.header.height.or(fref.height),
                )
            } else if let Some(ref b64) = fref.data_base64 {
                let raw = BASE64_STANDARD.decode(b64).map_err(|err| {
                    EmbodiedError::InvalidArgument(format!(
                        "invalid inline base64 media frame '{}': {err}",
                        fref.frame_id
                    ))
                })?;
                (Bytes::from(raw), fref.mime.clone(), fref.width, fref.height)
            } else {
                return Err(EmbodiedError::NotFound(format!(
                    "media frame '{}' not found in Body '{}' binary buffer",
                    fref.frame_id, body_id
                )));
            };

        let ext = mime_extension(&mime);
        let name = Some(format!("{}_{}.{ext}", fref.stream_id, fref.frame_id));
        let uploaded = self.host.upload_blob(bytes, mime, name, cancel).await?;
        Ok((uploaded, width, height))
    }

    /// Uploads a raw `frame_id` (e.g. attached to a `BodyEvent::Emergency`) to `/v1/blobs` if present.
    pub(crate) async fn upload_frame_id_if_cached(
        &self,
        body_id: &str,
        frame_id: &str,
        cancel: &CancelToken,
    ) -> Option<Part> {
        let decoded = self.take_or_get_media_frame(body_id, frame_id)?;
        let ext = mime_extension(&decoded.header.mime);
        let name = Some(format!("{}_{}.{ext}", decoded.header.stream_id, frame_id));
        self.host
            .upload_blob(decoded.payload, decoded.header.mime, name, cancel)
            .await
            .ok()
            .map(|u| u.part)
    }

    /// Fails all pending `body.sense` and `body.invoke_tool` callers bound to `(body_id, connection_id)`
    /// immediately so transport drops never stall callers for 10s–60s.
    pub(crate) async fn fail_pending_for_connection(&self, body_id: &str, connection_id: u64) {
        self.pending_senses.lock().await.retain(|_, pending| {
            !(pending.body_id == body_id && pending.connection_id == connection_id)
        });
        self.pending_tools.lock().await.retain(|_, pending| {
            !(pending.body_id == body_id && pending.connection_id == connection_id)
        });
    }

    /// Fails all pending `body.sense` and `body.invoke_tool` callers bound to `body_id`.
    pub(crate) async fn fail_pending_for_body(&self, body_id: &str) {
        self.pending_senses
            .lock()
            .await
            .retain(|_, pending| pending.body_id != body_id);
        self.pending_tools
            .lock()
            .await
            .retain(|_, pending| pending.body_id != body_id);
    }

    /// Fails all pending RPC callers across all Bodies on daemon shutdown.
    pub(crate) async fn fail_all_pending(&self) {
        self.pending_senses.lock().await.clear();
        self.pending_tools.lock().await.clear();
    }

    /// Sends an on-demand `body.sense` request and awaits the correlated `body.sense_result`.
    pub(crate) async fn sense(
        &self,
        body_id: &str,
        include_media: bool,
        stream_ids: Vec<String>,
        cancel: &CancelToken,
    ) -> Result<BodyPerceptionFrame> {
        let handle = self.connection_handle(body_id).ok_or_else(|| {
            EmbodiedError::TemporarilyUnavailable(format!(
                "body '{body_id}' is offline, waiting for reconnect"
            ))
        })?;
        let connection_id = handle.connection_id();
        let request_id = next_req_id("sense");
        let (tx, rx) = oneshot::channel();
        self.pending_senses.lock().await.insert(
            request_id.clone(),
            PendingSenseCall {
                body_id: body_id.to_owned(),
                connection_id,
                tx,
            },
        );

        if let Err(err) = handle
            .sense(BodySenseRequest {
                request_id: request_id.clone(),
                include_media,
                stream_ids,
            })
            .await
        {
            self.pending_senses.lock().await.remove(&request_id);
            return Err(err);
        }

        let timed = tokio::time::timeout(DEFAULT_SENSE_TIMEOUT, rx);
        match cancel.run_until_cancelled(timed).await {
            None => {
                self.pending_senses.lock().await.remove(&request_id);
                Err(EmbodiedError::Cancelled)
            }
            Some(Err(_)) => {
                self.pending_senses.lock().await.remove(&request_id);
                Err(EmbodiedError::Timeout(format!(
                    "body.sense on '{body_id}' timed out"
                )))
            }
            Some(Ok(Err(_))) => Err(EmbodiedError::TemporarilyUnavailable(format!(
                "body '{body_id}' disconnected during body.sense"
            ))),
            Some(Ok(Ok(frame))) => Ok(frame),
        }
    }

    /// Completes a pending `body.sense` correlation slot after verifying `(body_id, connection_id)` ownership.
    pub(crate) async fn complete_sense(
        &self,
        body_id: &str,
        connection_id: u64,
        request_id: &str,
        frame: BodyPerceptionFrame,
    ) {
        let mut guard = self.pending_senses.lock().await;
        let Some(entry) = guard.get(request_id) else {
            return;
        };
        if entry.body_id != body_id || entry.connection_id != connection_id {
            warn!(
                sender_body_id = %body_id,
                sender_connection_id = connection_id,
                expected_body_id = %entry.body_id,
                expected_connection_id = entry.connection_id,
                request_id = %request_id,
                "ignoring body.sense_result from mismatched body/connection"
            );
            return;
        }
        if let Some(pending) = guard.remove(request_id) {
            let _ = pending.tx.send(frame);
        }
    }

    async fn resolve_tool_blobs(
        &self,
        body_id: &str,
        tool_name: &str,
        args: &Value,
        cancel: &CancelToken,
    ) -> Result<BTreeMap<String, BodyBlobAttachment>> {
        let Some(handshake) = self.handshake(body_id) else {
            return Ok(BTreeMap::new());
        };
        let specs: Vec<_> = handshake
            .tool_blob_inputs
            .iter()
            .filter(|spec| spec.tool_name == tool_name)
            .collect();
        if specs.is_empty() {
            return Ok(BTreeMap::new());
        }

        let mut blobs = BTreeMap::new();
        let mut total_bytes: u64 = 0;
        for spec in specs {
            let Some(raw_id) = args
                .get(&spec.arg_name)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let blob_id = BlobId::new(raw_id).map_err(|err| {
                EmbodiedError::InvalidArgument(format!(
                    "invalid blob ID '{raw_id}' in parameter '{}': {err}",
                    spec.arg_name
                ))
            })?;
            let max_bytes = spec
                .max_bytes
                .unwrap_or(DEFAULT_TOOL_BLOB_INPUT_MAX_BYTES)
                .min(MAX_TOOL_BLOB_INPUT_BYTES);
            let downloaded = cancel
                .run_until_cancelled(self.host.download_blob(&blob_id, max_bytes))
                .await
                .ok_or(EmbodiedError::Cancelled)??;
            if !mime_matches_allowlist(&downloaded.mime, &spec.allowed_mimes) {
                return Err(EmbodiedError::InvalidArgument(format!(
                    "blob '{blob_id}' in parameter '{}' has media type '{}'; expected one of: {}",
                    spec.arg_name,
                    downloaded.mime,
                    spec.allowed_mimes.join(", ")
                )));
            }
            if !blobs.contains_key(blob_id.as_str()) {
                total_bytes = total_bytes.saturating_add(downloaded.size_bytes);
                if total_bytes > MAX_TOTAL_TOOL_BLOB_INPUT_BYTES {
                    return Err(EmbodiedError::LimitExceeded(format!(
                        "aggregate tool blob attachments ({total_bytes} bytes) exceed limit ({MAX_TOTAL_TOOL_BLOB_INPUT_BYTES} bytes)"
                    )));
                }
                blobs.insert(
                    blob_id.as_str().to_owned(),
                    BodyBlobAttachment {
                        blob_id: downloaded.blob_id.as_str().to_owned(),
                        mime: downloaded.mime,
                        name: downloaded.name,
                        size_bytes: downloaded.size_bytes,
                        data_base64: BASE64_STANDARD.encode(&downloaded.bytes),
                    },
                );
            }
        }
        Ok(blobs)
    }

    /// Invokes a Body-declared System-2 domain tool via `body.invoke_tool`, relaying progress and
    /// cooperative `body.tool_cancel` on `cancel`, and converting media parts via `/v1/blobs`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn invoke_domain_tool(
        &self,
        body_id: &str,
        tool_name: &str,
        control_revision: u64,
        dialogue_watermark: Option<u64>,
        args: Value,
        progress_tx: Option<ToolProgressSender>,
        cancel: &CancelToken,
    ) -> Result<(CapabilityOutput, Option<u64>)> {
        let Some(handle) = self.connection_handle(body_id) else {
            return Err(EmbodiedError::TemporarilyUnavailable(format!(
                "body '{body_id}' is offline, waiting for reconnect"
            )));
        };
        let connection_id = handle.connection_id();

        let blobs = self
            .resolve_tool_blobs(body_id, tool_name, &args, cancel)
            .await?;
        let call_id = next_req_id("btool");
        let (tx, rx) = oneshot::channel();
        self.pending_tools.lock().await.insert(
            call_id.clone(),
            PendingToolCall {
                body_id: body_id.to_owned(),
                connection_id,
                tx,
                progress_tx,
            },
        );

        if let Err(err) = handle
            .invoke_tool(BodyInvokeToolCommand {
                control_revision,
                call_id: call_id.clone(),
                tool_name: tool_name.to_owned(),
                args,
                blobs,
                dialogue_watermark,
                timeout_ms: DEFAULT_TOOL_TIMEOUT_MS,
            })
            .await
        {
            self.pending_tools.lock().await.remove(&call_id);
            return Err(err);
        }

        let timed = tokio::time::timeout(Duration::from_millis(DEFAULT_TOOL_TIMEOUT_MS), rx);
        let raw_result = match cancel.run_until_cancelled(timed).await {
            None => {
                self.pending_tools.lock().await.remove(&call_id);
                let _ = handle
                    .cancel_tool(BodyToolCancelCommand {
                        call_id,
                        reason: "cancelled by brain or emergency preemption".to_owned(),
                    })
                    .await;
                return Err(EmbodiedError::Cancelled);
            }
            Some(Err(_)) => {
                self.pending_tools.lock().await.remove(&call_id);
                let _ = handle
                    .cancel_tool(BodyToolCancelCommand {
                        call_id,
                        reason: "tool invocation timeout".to_owned(),
                    })
                    .await;
                return Err(EmbodiedError::Timeout(format!(
                    "body domain tool '{body_id}.{tool_name}' timed out"
                )));
            }
            Some(Ok(Err(_))) => {
                return Err(EmbodiedError::TemporarilyUnavailable(format!(
                    "body '{body_id}' disconnected while executing tool '{tool_name}'"
                )));
            }
            Some(Ok(Ok(res))) => res,
        };

        let parts = self
            .render_tool_result_parts(body_id, raw_result.parts, cancel)
            .await?;

        let output = if raw_result.is_error {
            CapabilityOutput::error(parts)
        } else {
            CapabilityOutput::ok(parts)
        };
        Ok((output, raw_result.dialogue_watermark))
    }

    async fn render_tool_result_parts(
        &self,
        body_id: &str,
        raw_parts: Vec<BodyToolPart>,
        cancel: &CancelToken,
    ) -> Result<Vec<Part>> {
        // Aggregate ceiling across all text + JSON parts in a single tool result (Media parts
        // spill out-of-band into `/v1/blobs` as tiny `Part::Blob` receipts).
        const MAX_TOOL_TOTAL_INLINE_BYTES: usize = MAX_TOOL_PART_OUTPUT_BYTES * 2;
        let mut parts = Vec::with_capacity(raw_parts.len());
        let mut text_sections: Vec<String> = Vec::new();
        let mut remaining_inline = MAX_TOOL_TOTAL_INLINE_BYTES;
        let mut omitted_inline_parts = 0_usize;

        let flush_text = |sections: &mut Vec<String>,
                          out: &mut Vec<Part>,
                          remaining: &mut usize,
                          omitted: &mut usize| {
            if sections.is_empty() {
                return;
            }
            let combined = sections.join("\n\n");
            sections.clear();
            let cap = (*remaining).min(MAX_TOOL_PART_OUTPUT_BYTES);
            if cap < 160 {
                *omitted += 1;
                return;
            }
            let wrapped = wrap_bounded_tool_text_with_cap(body_id, &combined, cap);
            *remaining = remaining.saturating_sub(wrapped.len());
            out.push(Part::text(wrapped));
        };

        for part in raw_parts {
            if cancel.is_cancelled() {
                return Err(EmbodiedError::Cancelled);
            }
            match part {
                BodyToolPart::Text { text } => {
                    text_sections.push(format_bounded_tool_text_section(&text));
                }
                BodyToolPart::Json { value } => {
                    flush_text(
                        &mut text_sections,
                        &mut parts,
                        &mut remaining_inline,
                        &mut omitted_inline_parts,
                    );
                    let cap = remaining_inline.min(MAX_TOOL_PART_OUTPUT_BYTES);
                    if cap < 256 {
                        omitted_inline_parts += 1;
                        continue;
                    }
                    let bounded = bound_tool_json_value_with_cap(&value, cap);
                    let rendered_len = serde_json::to_string(&bounded).map_or(cap, |s| s.len());
                    remaining_inline = remaining_inline.saturating_sub(rendered_len);
                    parts.push(Part::data("untrusted_body_json", bounded));
                }
                BodyToolPart::Media { frame } => {
                    flush_text(
                        &mut text_sections,
                        &mut parts,
                        &mut remaining_inline,
                        &mut omitted_inline_parts,
                    );
                    match self.upload_media_ref_to_blob(body_id, &frame, cancel).await {
                        Ok((uploaded, _, _)) => parts.push(uploaded.part),
                        Err(EmbodiedError::Cancelled) => return Err(EmbodiedError::Cancelled),
                        Err(err) => {
                            parts.push(Part::text(format!(
                                "[media frame '{}' unavailable: {err}]",
                                frame.frame_id
                            )));
                        }
                    }
                }
            }
        }
        flush_text(
            &mut text_sections,
            &mut parts,
            &mut remaining_inline,
            &mut omitted_inline_parts,
        );
        if omitted_inline_parts > 0 {
            parts.push(Part::text(format!(
                "[{omitted_inline_parts} additional inline output part(s) omitted due to size budget]"
            )));
        }
        if parts.is_empty() {
            parts.push(Part::text("ok"));
        }
        Ok(parts)
    }

    /// Relays a `body.tool_progress` heartbeat to the active caller after verifying ownership.
    pub(crate) async fn handle_tool_progress(
        &self,
        body_id: &str,
        connection_id: u64,
        progress: BodyToolProgress,
    ) {
        let guard = self.pending_tools.lock().await;
        if let Some(pending) = guard.get(&progress.call_id) {
            if pending.body_id != body_id || pending.connection_id != connection_id {
                warn!(
                    sender_body_id = %body_id,
                    sender_connection_id = connection_id,
                    expected_body_id = %pending.body_id,
                    expected_connection_id = pending.connection_id,
                    call_id = %progress.call_id,
                    "ignoring body.tool_progress from mismatched body/connection"
                );
                return;
            }
            if let Some(ref tx) = pending.progress_tx {
                let _ = tx.send(progress.message);
            }
        }
    }

    /// Completes a pending `body.invoke_tool` call after verifying `(body_id, connection_id)` ownership.
    pub(crate) async fn complete_tool_result(
        &self,
        body_id: &str,
        connection_id: u64,
        result: BodyToolResult,
    ) {
        let mut guard = self.pending_tools.lock().await;
        let Some(entry) = guard.get(&result.call_id) else {
            return;
        };
        if entry.body_id != body_id || entry.connection_id != connection_id {
            warn!(
                sender_body_id = %body_id,
                sender_connection_id = connection_id,
                expected_body_id = %entry.body_id,
                expected_connection_id = entry.connection_id,
                call_id = %result.call_id,
                "ignoring body.tool_result from mismatched body/connection"
            );
            return;
        }
        if let Some(pending) = guard.remove(&result.call_id) {
            let _ = pending.tx.send(result);
        }
    }
}

fn format_bounded_tool_text_section(text: &str) -> String {
    const CONTENT_CAP: usize = MAX_TOOL_PART_OUTPUT_BYTES - 256;
    if text.len() <= CONTENT_CAP {
        return text.to_owned();
    }
    let notice = format!(
        "\n[truncated: {} bytes total; query a narrower filter or inspect specific fields]",
        text.len()
    );
    let prefix = sanitize_untrusted_text(text, CONTENT_CAP.saturating_sub(notice.len()));
    format!("{prefix}{notice}")
}

fn wrap_bounded_tool_text_with_cap(body_id: &str, text: &str, max_bytes: usize) -> String {
    let content_cap = max_bytes.saturating_sub(128);
    if text.len() <= content_cap {
        return wrap_untrusted_body_telemetry(body_id, text, max_bytes);
    }
    let notice = format!(
        "\n[truncated: {} bytes total; query a narrower filter or inspect specific fields]",
        text.len()
    );
    let prefix = sanitize_untrusted_text(text, content_cap.saturating_sub(notice.len()));
    wrap_untrusted_body_telemetry(body_id, &format!("{prefix}{notice}"), max_bytes)
}

fn bound_tool_json_value_with_cap(value: &Value, max_bytes: usize) -> Value {
    let content_cap = max_bytes.saturating_sub(256);
    let rendered = serde_json::to_string(value).unwrap_or_default();
    if rendered.len() <= content_cap {
        return value.clone();
    }
    // Never emit broken mid-JSON syntax: build a valid truncated JSON summary envelope and
    // account for `omitted_keys` bytes so the resulting JSON strictly honors `content_cap`.
    let mut summary = serde_json::Map::new();
    summary.insert("truncated".to_owned(), Value::Bool(true));
    summary.insert(
        "original_bytes".to_owned(),
        Value::from(rendered.len() as u64),
    );
    if let Some(obj) = value.as_object() {
        let mut kept = serde_json::Map::new();
        let mut omitted_keys = Vec::new();
        let mut omitted_overflow = 0_u64;
        let mut used = 160_usize;
        for (k, v) in obj {
            let entry_len = serde_json::to_string(v).map_or(usize::MAX, |s| s.len() + k.len() + 6);
            if used.saturating_add(entry_len) <= content_cap {
                kept.insert(k.clone(), v.clone());
                used += entry_len;
            } else {
                let key_len = k.len().saturating_add(4);
                if used.saturating_add(key_len) <= content_cap {
                    omitted_keys.push(Value::String(k.clone()));
                    used += key_len;
                } else {
                    omitted_overflow += 1;
                }
            }
        }
        summary.insert("fields".to_owned(), Value::Object(kept));
        if !omitted_keys.is_empty() {
            summary.insert("omitted_keys".to_owned(), Value::Array(omitted_keys));
        }
        if omitted_overflow > 0 {
            summary.insert(
                "omitted_keys_overflow".to_owned(),
                Value::from(omitted_overflow),
            );
        }
    } else if let Some(arr) = value.as_array() {
        let mut kept = Vec::new();
        let mut used = 160_usize;
        for item in arr {
            let item_len = serde_json::to_string(item).map_or(usize::MAX, |s| s.len() + 2);
            if used.saturating_add(item_len) <= content_cap {
                kept.push(item.clone());
                used += item_len;
            } else {
                break;
            }
        }
        summary.insert("total_items".to_owned(), Value::from(arr.len() as u64));
        summary.insert("items".to_owned(), Value::Array(kept));
    } else {
        summary.insert(
            "preview".to_owned(),
            Value::String(sanitize_untrusted_text(&rendered, content_cap.min(512))),
        );
    }
    Value::Object(summary)
}

fn mime_extension(mime: &str) -> &'static str {
    let essence = mime
        .split(';')
        .next()
        .unwrap_or(mime)
        .trim()
        .to_ascii_lowercase();
    match essence.as_str() {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        "audio/wav" => "wav",
        "audio/ogg" => "ogg",
        "application/json" => "json",
        _ => "bin",
    }
}
