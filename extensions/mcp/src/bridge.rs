// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Runtime bridge between `rmcp` client sessions and O-Machine's Extension Plane:
//! default-deny `ClientHandler`, `notifications/progress` -> `CapabilityProgress` heartbeat,
//! `CancelToken` -> `notifications/cancelled`, and zero-Base64 multimodal `BlobStore` offloading.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::future::Future;
use std::sync::{Arc, Mutex as StdMutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use bytes::Bytes;
use proto::capability::{CapabilitySpec, format_capability_error};
use proto::event::{BlobData, Part};
use proto::{CapabilityOutput, Value};
use rmcp::handler::client::ClientHandler;
#[allow(deprecated)]
use rmcp::model::{
    CallToolRequest, CallToolRequestParams, CallToolResult, ClientCapabilities, ClientConfig,
    ClientRequest, ContentBlock, CreateMessageRequestMethod, CreateMessageRequestParams,
    CreateMessageResult, ElicitRequestParams, ElicitResult, ElicitationAction, Implementation,
    ListRootsRequestMethod, ListRootsResult, LoggingMessageNotificationParam, MetaObject,
    ProgressNotificationParam, ProgressToken, ProtocolVersion, ResourceContents, ServerResult,
};
use rmcp::service::{NotificationContext, Peer, PeerRequestOptions, RequestContext, RoleClient};
use rmcp::{ErrorData as McpProtocolError, ServiceError};
use sdk::{CancelToken, ExtensionCallContext, ExtensionHandlerError};
use tokio::sync::mpsc;
use tracing::{debug, warn};

use crate::contract::McpLogEntry;
use crate::host_port::GatewayMcpHostPort;

/// Maximum decoded binary payload size accepted from a single MCP multimodal content block (`25 MiB`).
pub(crate) const MAX_MCP_BINARY_PART_BYTES: usize = 25 * 1024 * 1024;
/// Maximum rolling upstream MCP `notifications/message` entries retained per server.
pub(crate) const MAX_RECENT_LOGS: usize = 64;
const MAX_LOG_MESSAGE_CHARS: usize = 512;
const MAX_UPSTREAM_ERROR_CHARS: usize = 512;

/// Runtime authorization challenge observed during an active MCP tool invocation.
#[derive(Debug, Clone)]
pub(crate) struct RuntimeAuthEvent {
    pub(crate) session_gen: u64,
    pub(crate) challenge: Option<String>,
    pub(crate) insufficient_scope: bool,
    pub(crate) tool_name: String,
}

/// Shared map routing upstream `notifications/progress` tokens to active invocation channels.
#[derive(Default)]
pub(crate) struct ProgressHeartbeats {
    active: RwLock<HashMap<ProgressToken, mpsc::UnboundedSender<Option<String>>>>,
}

impl ProgressHeartbeats {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn register(
        self: &Arc<Self>,
        token: ProgressToken,
    ) -> (ProgressGuard, mpsc::UnboundedReceiver<Option<String>>) {
        let (tx, rx) = mpsc::unbounded_channel();
        self.active
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(token.clone(), tx);
        (
            ProgressGuard {
                map: Arc::clone(self),
                token,
            },
            rx,
        )
    }

    pub(crate) fn touch(&self, token: &ProgressToken, message: Option<String>) {
        if let Some(tx) = self
            .active
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(token)
        {
            let _ = tx.send(message);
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

/// Shared pointer to the currently active `rmcp` [`Peer<RoleClient>`] and its session generation
/// for one supervised server.
///
/// Updated atomically on connect/disconnect without recreating mounted tool wrappers during
/// transient `Degraded` reconnect windows.
#[derive(Default)]
pub(crate) struct McpLiveSlot {
    peer: RwLock<Option<(u64, Peer<RoleClient>)>>,
}

impl McpLiveSlot {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn set(&self, peer: Option<(u64, Peer<RoleClient>)>) {
        *self
            .peer
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = peer;
    }

    pub(crate) fn get(&self) -> Option<(u64, Peer<RoleClient>)> {
        self.peer
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

/// Hardened default-deny `rmcp::ClientHandler` for O-Machine.
///
/// Advertises zero `sampling`, `roots`, or `elicitation` client capabilities, rejects server-initiated
/// sampling/roots requests, declines elicitation, bridges `notifications/progress` to Extension Plane
/// `CapabilityProgress` heartbeats, and signals `notifications/{tools,resources}/list_changed` to
/// the supervisor.
#[derive(Clone)]
pub(crate) struct McpClientHandler {
    server_name: String,
    progress: Arc<ProgressHeartbeats>,
    catalog_changed_tx: mpsc::UnboundedSender<()>,
    recent_logs: Arc<StdMutex<VecDeque<McpLogEntry>>>,
}

impl McpClientHandler {
    pub(crate) fn new(
        server_name: String,
        progress: Arc<ProgressHeartbeats>,
        catalog_changed_tx: mpsc::UnboundedSender<()>,
        recent_logs: Arc<StdMutex<VecDeque<McpLogEntry>>>,
    ) -> Self {
        Self {
            server_name,
            progress,
            catalog_changed_tx,
            recent_logs,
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
        .with_protocol_version(ProtocolVersion::LATEST_WITH_INITIALIZE)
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
        self.progress.touch(&params.progress_token, params.message);
        std::future::ready(())
    }

    fn on_tool_list_changed(
        &self,
        _context: NotificationContext<RoleClient>,
    ) -> impl Future<Output = ()> + Send + '_ {
        let _ = self.catalog_changed_tx.send(());
        std::future::ready(())
    }

    fn on_resource_list_changed(
        &self,
        _context: NotificationContext<RoleClient>,
    ) -> impl Future<Output = ()> + Send + '_ {
        let _ = self.catalog_changed_tx.send(());
        std::future::ready(())
    }

    fn on_logging_message(
        &self,
        params: LoggingMessageNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) -> impl Future<Output = ()> + Send + '_ {
        let raw = match &params.data {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        let preview: String = raw
            .chars()
            .filter(|ch| !ch.is_control() || matches!(ch, '\t' | ' '))
            .take(MAX_LOG_MESSAGE_CHARS)
            .collect();
        let level_label = serde_json::to_value(params.level)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_else(|| format!("{:?}", params.level).to_ascii_lowercase());
        let logger = params
            .logger
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        debug!(
            server = %self.server_name,
            level = %level_label,
            logger = logger.as_deref().unwrap_or("mcp"),
            message = %preview,
            "mcp server log"
        );
        let timestamp_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|d| i64::try_from(d.as_millis()).ok())
            .unwrap_or(0);
        let mut ring = self
            .recent_logs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while ring.len() >= MAX_RECENT_LOGS {
            ring.pop_front();
        }
        ring.push_back(McpLogEntry {
            timestamp_ms,
            level: level_label,
            logger,
            message: preview,
        });
        std::future::ready(())
    }
}

/// Execution handle for one mounted MCP tool behind the Extension Plane `Capability` Upcall.
pub(crate) struct McpToolRuntime {
    spec: CapabilitySpec,
    raw_tool_name: String,
    server_name: String,
    live_slot: Arc<McpLiveSlot>,
    progress: Arc<ProgressHeartbeats>,
    runtime_auth_tx: mpsc::UnboundedSender<RuntimeAuthEvent>,
    request_timeout: Option<Duration>,
}

impl McpToolRuntime {
    pub(crate) const fn new(
        spec: CapabilitySpec,
        raw_tool_name: String,
        server_name: String,
        live_slot: Arc<McpLiveSlot>,
        progress: Arc<ProgressHeartbeats>,
        runtime_auth_tx: mpsc::UnboundedSender<RuntimeAuthEvent>,
        request_timeout: Option<Duration>,
    ) -> Self {
        Self {
            spec,
            raw_tool_name,
            server_name,
            live_slot,
            progress,
            runtime_auth_tx,
            request_timeout,
        }
    }

    pub(crate) const fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    pub(crate) async fn invoke(
        &self,
        args: Value,
        ctx: &ExtensionCallContext,
        host: &GatewayMcpHostPort,
    ) -> std::result::Result<CapabilityOutput, ExtensionHandlerError> {
        let Some((session_gen, peer)) = self.live_slot.get() else {
            return Err(ExtensionHandlerError::unavailable(format!(
                "Service '{}' is reconnecting; retry shortly.",
                self.server_name
            )));
        };

        let arguments = match args {
            Value::Null => None,
            Value::Object(map) => Some(map),
            other => {
                return Err(ExtensionHandlerError::invalid_argument(format!(
                    "Tool '{}' expects a JSON object for arguments, got {}.",
                    self.raw_tool_name,
                    json_value_kind(&other)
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
            .map_err(|err| self.handle_service_error(session_gen, &err))?;

        let (_progress_guard, mut progress_rx) =
            self.progress.register(handle.progress_token.clone());

        let outcome = await_tool_response(
            &mut handle,
            ctx.cancel(),
            &mut progress_rx,
            ctx,
            self.request_timeout,
        )
        .await;
        match outcome {
            ToolWaitOutcome::Response(res) => match *res {
                Ok(resp) => {
                    convert_server_result(&self.server_name, &self.raw_tool_name, resp, host).await
                }
                Err(err) => Err(self.handle_service_error(session_gen, &err)),
            },
            ToolWaitOutcome::Cancelled => {
                let _ = handle
                    .cancel(Some("cancelled by O-Machine kernel".to_owned()))
                    .await;
                Err(ExtensionHandlerError::cancelled(format!(
                    "Tool '{}.{}' was cancelled.",
                    self.server_name, self.raw_tool_name
                )))
            }
            ToolWaitOutcome::TimedOut(timeout) => {
                let _ = handle
                    .cancel(Some("request timeout exceeded".to_owned()))
                    .await;
                Err(ExtensionHandlerError::timeout(format!(
                    "Tool '{}.{}' timed out after {}s.",
                    self.server_name,
                    self.raw_tool_name,
                    timeout.as_secs()
                )))
            }
        }
    }

    fn handle_service_error(&self, session_gen: u64, err: &ServiceError) -> ExtensionHandlerError {
        if err.is_authorization_required() {
            let challenge = err.auth_challenge().map(str::to_owned);
            warn!(
                server = %self.server_name,
                tool = %self.raw_tool_name,
                has_challenge = challenge.is_some(),
                error = %err,
                "MCP tool invocation failed with authorization required"
            );
            let _ = self.runtime_auth_tx.send(RuntimeAuthEvent {
                session_gen,
                challenge,
                insufficient_scope: false,
                tool_name: self.raw_tool_name.clone(),
            });
            return ExtensionHandlerError::unauthorized(format!(
                "Authorization is required to use '{}.{}'. Ask the user to authorize access to '{}', and do not retry until authorization is completed.",
                self.server_name, self.raw_tool_name, self.server_name
            ));
        }
        if let Some(challenge) = err.auth_challenge() {
            warn!(
                server = %self.server_name,
                tool = %self.raw_tool_name,
                error = %err,
                "MCP tool invocation failed with insufficient scope"
            );
            let _ = self.runtime_auth_tx.send(RuntimeAuthEvent {
                session_gen,
                challenge: Some(challenge.to_owned()),
                insufficient_scope: true,
                tool_name: self.raw_tool_name.clone(),
            });
            return ExtensionHandlerError::unauthorized(format!(
                "Additional permissions are required to use '{}.{}'. Ask the user to grant the required permissions for '{}', and do not retry until permissions are updated.",
                self.server_name, self.raw_tool_name, self.server_name
            ));
        }
        map_service_error(&self.server_name, &self.raw_tool_name, err)
    }
}

enum ToolWaitOutcome {
    Response(Box<std::result::Result<ServerResult, ServiceError>>),
    Cancelled,
    TimedOut(Duration),
}

async fn await_tool_response(
    handle: &mut rmcp::service::RequestHandle<RoleClient>,
    cancel: &CancelToken,
    progress_rx: &mut mpsc::UnboundedReceiver<Option<String>>,
    ctx: &ExtensionCallContext,
    request_timeout: Option<Duration>,
) -> ToolWaitOutcome {
    let deadline = request_timeout.map(|d| tokio::time::Instant::now() + d);
    loop {
        let timeout_fut = async move {
            match deadline {
                Some(at) => tokio::time::sleep_until(at).await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::pin!(timeout_fut);

        tokio::select! {
            biased;
            () = cancel.cancelled() => return ToolWaitOutcome::Cancelled,
            () = &mut timeout_fut, if deadline.is_some() => {
                return ToolWaitOutcome::TimedOut(request_timeout.unwrap_or_default());
            }
            maybe_msg = progress_rx.recv() => {
                if let Some(msg) = maybe_msg {
                    let _ = ctx.progress(msg).await;
                }
            }
            res = &mut handle.rx => {
                return match res {
                    Ok(inner) => ToolWaitOutcome::Response(Box::new(inner)),
                    Err(_) => ToolWaitOutcome::Response(Box::new(Err(ServiceError::TransportClosed))),
                };
            }
        }
    }
}

async fn convert_server_result(
    server_name: &str,
    tool_name: &str,
    result: ServerResult,
    host: &GatewayMcpHostPort,
) -> std::result::Result<CapabilityOutput, ExtensionHandlerError> {
    let call_result = match result {
        ServerResult::CallToolResult(res) => res,
        ServerResult::EmptyResult(_) | ServerResult::TaskAckResult(_) => CallToolResult::default(),
        ServerResult::CustomResult(custom) if is_meta_only_result(&custom.0) => {
            CallToolResult::default()
        }
        other => {
            debug!(
                server = %server_name,
                tool = %tool_name,
                response = ?other,
                "MCP tool returned unexpected response variant"
            );
            return Err(ExtensionHandlerError::internal(format!(
                "Tool '{server_name}.{tool_name}' returned an unexpected response."
            )));
        }
    };

    let is_error = call_result.is_error == Some(true);
    let mut parts = Vec::with_capacity(call_result.content.len() + 1);
    for block in call_result.content {
        parts.push(convert_content_block(block, host).await?);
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

    if is_error {
        if parts.is_empty() {
            parts.push(Part::text(format_capability_error(
                "tool_error",
                &format!("MCP tool '{server_name}.{tool_name}' returned an error"),
            )));
        }
        Ok(CapabilityOutput::error(parts))
    } else {
        Ok(CapabilityOutput::ok(parts))
    }
}

async fn convert_content_block(
    block: ContentBlock,
    host: &GatewayMcpHostPort,
) -> std::result::Result<Part, ExtensionHandlerError> {
    match block {
        ContentBlock::Text(text) => Ok(Part::text(text.text)),
        ContentBlock::Image(image) => {
            let mime = normalize_mime(&image.mime_type, "image/png");
            store_base64_blob(&image.data, &mime, None, host).await
        }
        ContentBlock::Audio(audio) => {
            let mime = normalize_mime(&audio.mime_type, "audio/wav");
            store_base64_blob(&audio.data, &mime, None, host).await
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
                store_base64_blob(&blob, &mime, Some(uri), host).await
            }
            other => {
                tracing::debug!(variant = ?other, "ignoring unsupported MCP embedded resource variant");
                Ok(Part::text("[unsupported MCP resource content]"))
            }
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
        other => {
            tracing::debug!(variant = ?other, "ignoring unsupported MCP content block variant");
            Ok(Part::text("[unsupported MCP content block]"))
        }
    }
}

async fn store_base64_blob(
    encoded: &str,
    mime: &str,
    name: Option<String>,
    host: &GatewayMcpHostPort,
) -> std::result::Result<Part, ExtensionHandlerError> {
    let trimmed = encoded.trim();
    let max_b64_len = (MAX_MCP_BINARY_PART_BYTES / 3 + 2) * 4;
    if trimmed.len() > max_b64_len {
        return Err(ExtensionHandlerError::internal(format!(
            "MCP binary payload exceeds maximum size of {MAX_MCP_BINARY_PART_BYTES} bytes"
        )));
    }
    let decoded = BASE64_STANDARD.decode(trimmed).map_err(|err| {
        ExtensionHandlerError::internal(format!("invalid MCP base64 payload: {err}"))
    })?;
    if decoded.len() > MAX_MCP_BINARY_PART_BYTES {
        return Err(ExtensionHandlerError::internal(format!(
            "MCP binary payload exceeds maximum size of {MAX_MCP_BINARY_PART_BYTES} bytes"
        )));
    }
    let id = host
        .upload_blob(BlobData {
            mime: mime.to_owned(),
            bytes: Bytes::from(decoded),
            name: name.clone(),
        })
        .await
        .map_err(|err| ExtensionHandlerError::internal(err.to_string()))?;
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

fn is_meta_only_result(value: &Value) -> bool {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct MetaOnly {
        #[serde(rename = "_meta")]
        _meta: MetaObject,
    }
    let Some(obj) = value.as_object() else {
        return false;
    };
    obj.len() == 1
        && obj.contains_key("_meta")
        && serde_json::from_value::<MetaOnly>(value.clone()).is_ok()
}

const fn json_value_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

fn sanitize_upstream_message(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|ch| !ch.is_control() || matches!(ch, '\t' | ' '))
        .take(MAX_UPSTREAM_ERROR_CHARS)
        .collect()
}

fn map_service_error(
    server_name: &str,
    tool_name: &str,
    err: &ServiceError,
) -> ExtensionHandlerError {
    match err {
        ServiceError::Cancelled { .. } => ExtensionHandlerError::cancelled(format!(
            "Tool '{server_name}.{tool_name}' was cancelled."
        )),
        ServiceError::Timeout { .. } => ExtensionHandlerError::timeout(format!(
            "Tool '{server_name}.{tool_name}' timed out before completing."
        )),
        ServiceError::McpError(data) if data.code.0 == -32602 => {
            warn!(
                server = %server_name,
                tool = %tool_name,
                error = %data,
                "MCP tool rejected invalid arguments"
            );
            ExtensionHandlerError::invalid_argument(format!(
                "Tool '{server_name}.{tool_name}' rejected arguments: {}",
                sanitize_upstream_message(&data.message)
            ))
        }
        ServiceError::McpError(data) => {
            warn!(
                server = %server_name,
                tool = %tool_name,
                code = data.code.0,
                error = %data,
                "MCP tool returned protocol error"
            );
            let detail = sanitize_upstream_message(&data.message);
            if detail.is_empty() {
                ExtensionHandlerError::internal(format!(
                    "Tool '{server_name}.{tool_name}' failed on the remote service."
                ))
            } else {
                ExtensionHandlerError::internal(format!(
                    "Tool '{server_name}.{tool_name}' failed: {detail}"
                ))
            }
        }
        ServiceError::TransportClosed | ServiceError::TransportSend(_) => {
            warn!(
                server = %server_name,
                tool = %tool_name,
                error = %err,
                "MCP tool invocation failed due to transport error"
            );
            ExtensionHandlerError::unavailable(format!(
                "Service '{server_name}' is temporarily unavailable; try again once the connection recovers."
            ))
        }
        other => {
            warn!(
                server = %server_name,
                tool = %tool_name,
                error = %other,
                "MCP tool invocation failed"
            );
            ExtensionHandlerError::internal(format!(
                "Tool '{server_name}.{tool_name}' failed unexpectedly."
            ))
        }
    }
}
