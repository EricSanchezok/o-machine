// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Runtime bridge between `rmcp` client sessions and O-Machine's `kernel::capability::Capability`:
//! default-deny `ClientHandler`, `notifications/progress` -> `Heartbeat`, `CancelToken` ->
//! `notifications/cancelled`, and zero-Base64 multimodal `BlobStore` offloading.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::future::Future;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use bytes::Bytes;
use kernel::capability::{Capability, Heartbeat, InvokeContext};
use kernel::{KernelError, Result as KernelResult};
use proto::Value;
use proto::capability::CapabilitySpec;
use proto::event::{BlobData, Part};
use rmcp::handler::client::ClientHandler;
#[allow(deprecated)]
use rmcp::model::{
    CallToolRequest, CallToolRequestParams, CallToolResult, ClientCapabilities, ClientConfig,
    ClientRequest, ContentBlock, CreateMessageRequestMethod, CreateMessageRequestParams,
    CreateMessageResult, ElicitRequestParams, ElicitResult, ElicitationAction, Implementation,
    ListRootsRequestMethod, ListRootsResult, LoggingMessageNotificationParam,
    ProgressNotificationParam, ProgressToken, ResourceContents, ServerResult,
};
use rmcp::service::{NotificationContext, Peer, PeerRequestOptions, RequestContext, RoleClient};
use rmcp::{ErrorData as McpProtocolError, ServiceError};
use tokio::sync::mpsc;
use tracing::debug;

/// Maximum decoded binary payload size accepted from a single MCP multimodal content block (`25 MiB`).
pub(crate) const MAX_MCP_BINARY_PART_BYTES: usize = 25 * 1024 * 1024;
const MAX_LOG_MESSAGE_CHARS: usize = 512;

/// Shared map routing upstream `notifications/progress` tokens to active invocation [`Heartbeat`]s.
#[derive(Default)]
pub(crate) struct ProgressHeartbeats {
    active: RwLock<HashMap<ProgressToken, Heartbeat>>,
}

impl ProgressHeartbeats {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn register(
        self: &Arc<Self>,
        token: ProgressToken,
        heartbeat: Heartbeat,
    ) -> ProgressGuard {
        self.active
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(token.clone(), heartbeat);
        ProgressGuard {
            map: Arc::clone(self),
            token,
        }
    }

    pub(crate) fn touch(&self, token: &ProgressToken) {
        if let Some(hb) = self
            .active
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(token)
        {
            hb.touch();
        }
    }
}

pub(crate) struct ProgressGuard {
    map: Arc<ProgressHeartbeats>,
    token: ProgressToken,
}

impl Drop for ProgressGuard {
    fn drop(&mut self) {
        self.map
            .active
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.token);
    }
}

/// Shared pointer to the currently active `rmcp` [`Peer<RoleClient>`] for one supervised server.
///
/// Updated atomically on connect/disconnect without recreating registered capabilities during
/// transient `Degraded` reconnect windows.
#[derive(Default)]
pub(crate) struct McpLiveSlot {
    peer: RwLock<Option<Peer<RoleClient>>>,
}

impl McpLiveSlot {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn set(&self, peer: Option<Peer<RoleClient>>) {
        *self
            .peer
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = peer;
    }

    pub(crate) fn get(&self) -> Option<Peer<RoleClient>> {
        self.peer
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

/// Hardened default-deny `rmcp::ClientHandler` for O-Machine.
///
/// Advertises zero `sampling`, `roots`, or `elicitation` client capabilities, rejects server-initiated
/// sampling/roots requests, declines elicitation, bridges `notifications/progress` to kernel
/// [`Heartbeat`] watchdogs, and signals `notifications/tools/list_changed` to the server supervisor.
#[derive(Clone)]
pub(crate) struct McpClientHandler {
    server_name: String,
    progress: Arc<ProgressHeartbeats>,
    tools_changed_tx: mpsc::UnboundedSender<()>,
}

impl McpClientHandler {
    pub(crate) fn new(
        server_name: String,
        progress: Arc<ProgressHeartbeats>,
        tools_changed_tx: mpsc::UnboundedSender<()>,
    ) -> Self {
        Self {
            server_name,
            progress,
            tools_changed_tx,
        }
    }
}

#[allow(deprecated)]
impl ClientHandler for McpClientHandler {
    fn get_info(&self) -> ClientConfig {
        ClientConfig::new(
            ClientCapabilities::default(),
            Implementation::new("o-machine", env!("CARGO_PKG_VERSION")),
        )
    }

    fn create_message(
        &self,
        _params: CreateMessageRequestParams,
        _context: RequestContext<RoleClient>,
    ) -> impl Future<Output = std::result::Result<CreateMessageResult, McpProtocolError>> + Send + '_
    {
        std::future::ready(Err(McpProtocolError::method_not_found::<
            CreateMessageRequestMethod,
        >()))
    }

    fn list_roots(
        &self,
        _context: RequestContext<RoleClient>,
    ) -> impl Future<Output = std::result::Result<ListRootsResult, McpProtocolError>> + Send + '_
    {
        std::future::ready(Err(McpProtocolError::method_not_found::<
            ListRootsRequestMethod,
        >()))
    }

    fn create_elicitation(
        &self,
        _request: ElicitRequestParams,
        _context: RequestContext<RoleClient>,
    ) -> impl Future<Output = std::result::Result<ElicitResult, McpProtocolError>> + Send + '_ {
        std::future::ready(Ok(ElicitResult::new(ElicitationAction::Decline)))
    }

    fn on_progress(
        &self,
        params: ProgressNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) -> impl Future<Output = ()> + Send + '_ {
        self.progress.touch(&params.progress_token);
        std::future::ready(())
    }

    fn on_tool_list_changed(
        &self,
        _context: NotificationContext<RoleClient>,
    ) -> impl Future<Output = ()> + Send + '_ {
        let _ = self.tools_changed_tx.send(());
        std::future::ready(())
    }

    fn on_logging_message(
        &self,
        params: LoggingMessageNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) -> impl Future<Output = ()> + Send + '_ {
        let raw = params.data.to_string();
        let preview: String = raw.chars().take(MAX_LOG_MESSAGE_CHARS).collect();
        debug!(
            server = %self.server_name,
            level = ?params.level,
            logger = params.logger.as_deref().unwrap_or("mcp"),
            message = %preview,
            "mcp server log"
        );
        std::future::ready(())
    }
}

/// Kernel [`Capability`] implementation backed by one tool on a supervised MCP server.
pub(crate) struct McpToolCapability {
    spec: CapabilitySpec,
    raw_tool_name: String,
    server_name: String,
    live_slot: Arc<McpLiveSlot>,
    progress: Arc<ProgressHeartbeats>,
    request_timeout: Option<Duration>,
}

impl McpToolCapability {
    pub(crate) const fn new(
        spec: CapabilitySpec,
        raw_tool_name: String,
        server_name: String,
        live_slot: Arc<McpLiveSlot>,
        progress: Arc<ProgressHeartbeats>,
        request_timeout: Option<Duration>,
    ) -> Self {
        Self {
            spec,
            raw_tool_name,
            server_name,
            live_slot,
            progress,
            request_timeout,
        }
    }
}

#[async_trait]
impl Capability for McpToolCapability {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, args: Value, ctx: InvokeContext) -> KernelResult<Vec<Part>> {
        let Some(peer) = self.live_slot.get() else {
            return Err(KernelError::CapabilityFailed(format!(
                "MCP server '{}' is reconnecting; retry shortly",
                self.server_name
            )));
        };

        let arguments = match args {
            Value::Null => None,
            Value::Object(map) => Some(map),
            other => {
                return Err(KernelError::InvalidArgument(format!(
                    "MCP tool '{}' expects a JSON object for arguments, got {other}",
                    self.raw_tool_name
                )));
            }
        };

        let mut params = CallToolRequestParams::new(Cow::Owned(self.raw_tool_name.clone()));
        if let Some(arguments) = arguments {
            params = params.with_arguments(arguments);
        }

        let mut handle = peer
            .send_cancellable_request(
                ClientRequest::CallToolRequest(CallToolRequest::new(params)),
                PeerRequestOptions::no_options(),
            )
            .await
            .map_err(|err| map_service_error(&self.server_name, &self.raw_tool_name, &err))?;

        let _progress_guard = self
            .progress
            .register(handle.progress_token.clone(), ctx.heartbeat.clone());

        let outcome = await_tool_response(&mut handle, &ctx, self.request_timeout).await;
        match outcome {
            ToolWaitOutcome::Response(res) => match *res {
                Ok(resp) => {
                    convert_server_result(&self.server_name, &self.raw_tool_name, resp, &ctx).await
                }
                Err(err) => Err(map_service_error(
                    &self.server_name,
                    &self.raw_tool_name,
                    &err,
                )),
            },
            ToolWaitOutcome::Cancelled => {
                let _ = handle
                    .cancel(Some("cancelled by O-Machine kernel".to_owned()))
                    .await;
                Err(KernelError::Cancelled)
            }
            ToolWaitOutcome::TimedOut(timeout) => {
                let _ = handle
                    .cancel(Some("request timeout exceeded".to_owned()))
                    .await;
                Err(KernelError::CapabilityFailed(format!(
                    "MCP tool '{}.{}' timed out after {}s",
                    self.server_name,
                    self.raw_tool_name,
                    timeout.as_secs()
                )))
            }
        }
    }
}

enum ToolWaitOutcome {
    Response(Box<std::result::Result<ServerResult, ServiceError>>),
    Cancelled,
    TimedOut(Duration),
}

async fn await_tool_response(
    handle: &mut rmcp::service::RequestHandle<RoleClient>,
    ctx: &InvokeContext,
    request_timeout: Option<Duration>,
) -> ToolWaitOutcome {
    match request_timeout {
        Some(timeout) => {
            let sleep = tokio::time::sleep(timeout);
            tokio::pin!(sleep);
            tokio::select! {
                biased;
                () = ctx.cancel.cancelled() => ToolWaitOutcome::Cancelled,
                () = &mut sleep => ToolWaitOutcome::TimedOut(timeout),
                res = &mut handle.rx => match res {
                    Ok(inner) => ToolWaitOutcome::Response(Box::new(inner)),
                    Err(_) => ToolWaitOutcome::Response(Box::new(Err(ServiceError::TransportClosed))),
                },
            }
        }
        None => {
            tokio::select! {
                biased;
                () = ctx.cancel.cancelled() => ToolWaitOutcome::Cancelled,
                res = &mut handle.rx => match res {
                    Ok(inner) => ToolWaitOutcome::Response(Box::new(inner)),
                    Err(_) => ToolWaitOutcome::Response(Box::new(Err(ServiceError::TransportClosed))),
                },
            }
        }
    }
}

async fn convert_server_result(
    server_name: &str,
    tool_name: &str,
    result: ServerResult,
    ctx: &InvokeContext,
) -> KernelResult<Vec<Part>> {
    let call_result = match result {
        ServerResult::CallToolResult(res) => res,
        ServerResult::EmptyResult(_) => CallToolResult::default(),
        other => {
            return Err(KernelError::CapabilityFailed(format!(
                "MCP tool '{server_name}.{tool_name}' returned unexpected response variant: {other:?}"
            )));
        }
    };

    if call_result.is_error == Some(true) {
        let error_text = render_error_text(&call_result);
        return Err(KernelError::CapabilityFailed(if error_text.is_empty() {
            format!("MCP tool '{server_name}.{tool_name}' returned an error")
        } else {
            error_text
        }));
    }

    let mut parts = Vec::with_capacity(call_result.content.len() + 1);
    for block in call_result.content {
        parts.push(convert_content_block(block, ctx).await?);
    }

    if let Some(structured) = call_result.structured_content {
        let duplicate_json_text = parts.len() == 1
            && matches!(&parts[0], Part::Text { text } if serde_json::from_str::<Value>(text).ok().as_ref() == Some(&structured));
        if !duplicate_json_text {
            parts.push(Part::Data {
                kind: "mcp_structured".to_owned(),
                payload: structured,
            });
        }
    }

    Ok(parts)
}

async fn convert_content_block(block: ContentBlock, ctx: &InvokeContext) -> KernelResult<Part> {
    match block {
        ContentBlock::Text(text) => Ok(Part::text(text.text)),
        ContentBlock::Image(image) => {
            let mime = normalize_mime(&image.mime_type, "image/png");
            store_base64_blob(&image.data, &mime, None, ctx).await
        }
        ContentBlock::Audio(audio) => {
            let mime = normalize_mime(&audio.mime_type, "audio/wav");
            store_base64_blob(&audio.data, &mime, None, ctx).await
        }
        ContentBlock::Resource(embedded) => match embedded.resource {
            ResourceContents::TextResourceContents { uri, text, .. } => {
                Ok(Part::text(format!("[resource: {uri}]\n{text}")))
            }
            ResourceContents::BlobResourceContents {
                uri,
                mime_type,
                blob,
                ..
            } => {
                let mime = normalize_mime(
                    mime_type.as_deref().unwrap_or("application/octet-stream"),
                    "application/octet-stream",
                );
                store_base64_blob(&blob, &mime, Some(uri), ctx).await
            }
            other => Ok(Part::text(format!("{other:?}"))),
        },
        ContentBlock::ResourceLink(res) => {
            let mut line = format!("[resource_link: {} ({})]", res.name, res.uri);
            if let Some(mime) = res.mime_type {
                let _ = write!(line, " [{mime}]");
            }
            if let Some(desc) = res.description
                && !desc.trim().is_empty()
            {
                let _ = write!(line, " — {desc}");
            }
            Ok(Part::text(line))
        }
        other => Ok(Part::text(format!("{other:?}"))),
    }
}

async fn store_base64_blob(
    encoded: &str,
    mime: &str,
    name: Option<String>,
    ctx: &InvokeContext,
) -> KernelResult<Part> {
    let trimmed = encoded.trim();
    // Base64 inflates 3 bytes -> 4 chars; pre-check bound before allocating decode buffer.
    let max_b64_len = (MAX_MCP_BINARY_PART_BYTES / 3 + 2) * 4;
    if trimmed.len() > max_b64_len {
        return Err(KernelError::CapabilityFailed(format!(
            "MCP binary payload exceeds maximum size of {MAX_MCP_BINARY_PART_BYTES} bytes"
        )));
    }
    let decoded = BASE64_STANDARD.decode(trimmed).map_err(|err| {
        KernelError::CapabilityFailed(format!("invalid MCP base64 payload: {err}"))
    })?;
    if decoded.len() > MAX_MCP_BINARY_PART_BYTES {
        return Err(KernelError::CapabilityFailed(format!(
            "MCP binary payload exceeds maximum size of {MAX_MCP_BINARY_PART_BYTES} bytes"
        )));
    }
    let id = ctx
        .blobs
        .put(BlobData {
            mime: mime.to_owned(),
            bytes: Bytes::from(decoded),
            name: name.clone(),
        })
        .await?;
    Ok(Part::Blob {
        id,
        mime: mime.to_owned(),
        name,
    })
}

fn normalize_mime(raw: &str, fallback: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn render_error_text(res: &CallToolResult) -> String {
    let mut lines: Vec<String> = res
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text(t) if !t.text.trim().is_empty() => Some(t.text.clone()),
            ContentBlock::Resource(e) => {
                let txt = e.get_text();
                (!txt.trim().is_empty()).then_some(txt)
            }
            _ => None,
        })
        .collect();
    if lines.is_empty()
        && let Some(structured) = &res.structured_content
    {
        lines.push(structured.to_string());
    }
    lines.join("\n")
}

fn map_service_error(server_name: &str, tool_name: &str, err: &ServiceError) -> KernelError {
    match err {
        ServiceError::Cancelled { .. } => KernelError::Cancelled,
        ServiceError::McpError(data) => KernelError::CapabilityFailed(format!(
            "MCP error from '{server_name}.{tool_name}': {data}"
        )),
        other => KernelError::CapabilityFailed(format!(
            "MCP call '{server_name}.{tool_name}' failed: {other}"
        )),
    }
}
