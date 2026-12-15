// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Internal host-boundary port (`EmbodiedHostPort`) decoupling `CerebellumRegistry`,
//! `BodyRegistry`, and `SessionCoordinator` cleanly from `oms` transport internals.

use std::collections::BTreeMap;
use std::sync::RwLock;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use bytes::Bytes;
use proto::capability::CapabilityGroup;
use proto::control::{BotTalkReceipt, BotTalkRequest};
use proto::event::{BlobData, Part, Priority};
use proto::signal::SignalEmitRequest;
use proto::skill::RemoteSkillSpec;
use proto::store::BotPatch;
use proto::{BlobId, BotId, SourceId, Value};
use sdk::{CancelToken, ExtensionSender, GatewayError, OMachineClient};

use crate::blob_bridge::{BlobBridge, UploadedBlob};
use crate::contract::{EmbodiedError, LABEL_EMBODIED_BODY, Result, signal_name};

/// Verified raw blob bytes downloaded from host `BlobStore` for a declared Body tool input.
#[derive(Debug, Clone)]
pub(crate) struct DownloadedBlob {
    pub(crate) blob_id: BlobId,
    pub(crate) mime: String,
    pub(crate) name: Option<String>,
    pub(crate) size_bytes: u64,
    pub(crate) bytes: Bytes,
}

/// Serializes `event` and emits it onto `SignalBus` under `<host.signal_prefix()>.<suffix>`.
pub(crate) async fn emit_typed_signal<T: serde::Serialize + Sync>(
    host: &dyn EmbodiedHostPort,
    suffix: &str,
    event: &T,
) {
    let Ok(payload) = serde_json::to_value(event) else {
        return;
    };
    let name = signal_name(host.signal_prefix(), suffix);
    let _ = host.emit_signal(&name, payload).await;
}

/// Async host-boundary port used by all `om-ext-embodied` subsystems.
#[async_trait]
pub(crate) trait EmbodiedHostPort: Send + Sync + 'static {
    /// Returns the authoritative `SourceId` assigned to this extension (e.g. `"ext:embodied"`).
    fn source_id(&self) -> &SourceId;

    /// Returns the active custom `SignalBus` prefix (e.g. `"embodied"` or `"embodied-lab"`).
    fn signal_prefix(&self) -> &str;

    /// Returns current Unix wall-clock milliseconds.
    fn now_ms(&self) -> i64 {
        system_now_ms()
    }

    /// Reads one exact relative key from scoped `StateStore` (`ext:embodied:*`).
    async fn state_get(&self, key: &str) -> Result<Option<Value>>;

    /// Writes one relative key into scoped `StateStore` (`ext:embodied:*`).
    async fn state_set(&self, key: &str, value: Value) -> Result<()>;

    /// Deletes one relative key from scoped `StateStore` (`ext:embodied:*`).
    async fn state_delete(&self, key: &str) -> Result<()>;

    /// Scans all entries matching relative `prefix` in scoped `StateStore`.
    async fn state_scan(&self, prefix: &str) -> Result<Vec<(String, Value)>>;

    /// Delivers an idempotent prioritized message to a bound specialist `Bot` (`bot.talk`).
    async fn bot_talk(
        &self,
        bot_id: &BotId,
        parts: Vec<Part>,
        priority: Priority,
        idempotency_key: Option<String>,
    ) -> Result<BotTalkReceipt>;

    /// Projects or clears `ext:embodied:body` on a specialist `Bot` (`bot.patch`, best-effort).
    async fn patch_bot_body_label(&self, bot_id: &BotId, body_id: Option<&str>) -> Result<()>;

    /// Emits a custom `embodied.*` signal on `SignalBus` (`signal.emit`).
    async fn emit_signal(&self, name: &str, payload: Value) -> Result<()>;

    /// Uploads raw binary media bytes to `/v1/blobs` returning a content-addressed receipt.
    async fn upload_blob(
        &self,
        bytes: Bytes,
        mime: String,
        name: Option<String>,
        cancel: &CancelToken,
    ) -> Result<UploadedBlob>;

    /// Downloads one verified host blob bounded strictly by `max_bytes`.
    async fn download_blob(&self, id: &BlobId, max_bytes: u64) -> Result<DownloadedBlob>;

    /// Uploads a UTF-8 skill document as a blob and returns its [`BlobId`].
    async fn upload_skill_blob(&self, content: &str, path_name: &str) -> Result<BlobId>;

    /// Atomically publishes the full list of live [`CapabilityGroup`]s over `WS /v1/extension`.
    async fn sync_capabilities(&self, groups: Vec<CapabilityGroup>) -> Result<()>;

    /// Atomically publishes the full list of live [`RemoteSkillSpec`] trees over `WS /v1/extension`.
    async fn sync_skills(&self, skills: Vec<RemoteSkillSpec>) -> Result<()>;
}

/// Production [`EmbodiedHostPort`] backed by [`OMachineClient`] + dynamic [`ExtensionSender`].
pub(crate) struct GatewayEmbodiedHostPort {
    source_id: SourceId,
    signal_prefix: String,
    omachine: OMachineClient,
    sender: RwLock<Option<ExtensionSender>>,
}

impl std::fmt::Debug for GatewayEmbodiedHostPort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GatewayEmbodiedHostPort")
            .field("source_id", &self.source_id)
            .field("signal_prefix", &self.signal_prefix)
            .finish_non_exhaustive()
    }
}

impl GatewayEmbodiedHostPort {
    /// Creates a host port backed by `omachine`, `signal_prefix`, and an optional initial `ExtensionSender`.
    #[must_use]
    pub(crate) fn new(
        source_id: SourceId,
        signal_prefix: String,
        omachine: OMachineClient,
        sender: Option<ExtensionSender>,
    ) -> Self {
        Self {
            source_id,
            signal_prefix,
            omachine,
            sender: RwLock::new(sender),
        }
    }

    /// Updates the live [`ExtensionSender`] handle (called once `ExtensionClient` is constructed).
    pub(crate) fn attach_sender(&self, sender: ExtensionSender) {
        let mut guard = self
            .sender
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(sender);
    }

    fn current_sender(&self) -> Option<ExtensionSender> {
        self.sender
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

#[async_trait]
impl EmbodiedHostPort for GatewayEmbodiedHostPort {
    fn source_id(&self) -> &SourceId {
        &self.source_id
    }

    fn signal_prefix(&self) -> &str {
        &self.signal_prefix
    }

    async fn state_get(&self, key: &str) -> Result<Option<Value>> {
        self.omachine
            .state()
            .get(key)
            .await
            .map_err(|err| EmbodiedError::Transport(format!("state.get '{key}' failed: {err}")))
    }

    async fn state_set(&self, key: &str, value: Value) -> Result<()> {
        self.omachine
            .state()
            .set(key, value)
            .await
            .map_err(|err| EmbodiedError::Transport(format!("state.set '{key}' failed: {err}")))
    }

    async fn state_delete(&self, key: &str) -> Result<()> {
        self.omachine
            .state()
            .delete(key)
            .await
            .map_err(|err| EmbodiedError::Transport(format!("state.delete '{key}' failed: {err}")))
    }

    async fn state_scan(&self, prefix: &str) -> Result<Vec<(String, Value)>> {
        let entries = self
            .omachine
            .state()
            .scan_all(prefix)
            .await
            .map_err(|err| {
                EmbodiedError::Transport(format!("state.scan '{prefix}' failed: {err}"))
            })?;
        Ok(entries
            .into_iter()
            .map(|entry| (entry.key, entry.value))
            .collect())
    }

    async fn bot_talk(
        &self,
        bot_id: &BotId,
        parts: Vec<Part>,
        priority: Priority,
        idempotency_key: Option<String>,
    ) -> Result<BotTalkReceipt> {
        self.omachine
            .bots()
            .talk(&BotTalkRequest {
                bot_id: bot_id.clone(),
                parts,
                priority,
                idempotency_key,
            })
            .await
            .map_err(|err| match err {
                GatewayError::NotFound(msg) => {
                    EmbodiedError::NotFound(format!("bot '{bot_id}' not found: {msg}"))
                }
                GatewayError::Control {
                    code,
                    message,
                    retryable: false,
                    ..
                } if code == "not_found" => {
                    EmbodiedError::NotFound(format!("bot '{bot_id}' not found: {message}"))
                }
                GatewayError::Control {
                    code,
                    message,
                    retryable: false,
                    ..
                } if matches!(
                    code.as_str(),
                    "conflict" | "bot_closed" | "invalid_state" | "failed_precondition"
                ) =>
                {
                    EmbodiedError::Conflict(format!("bot '{bot_id}' unavailable: {message}"))
                }
                other => EmbodiedError::Transport(format!("bot.talk '{bot_id}' failed: {other}")),
            })
    }

    async fn patch_bot_body_label(&self, bot_id: &BotId, body_id: Option<&str>) -> Result<()> {
        let patch = BotPatch {
            labels: BTreeMap::from([(LABEL_EMBODIED_BODY.to_owned(), body_id.map(str::to_owned))]),
            ..Default::default()
        };
        self.omachine
            .bots()
            .patch(bot_id, &patch)
            .await
            .map(|_| ())
            .map_err(|err| EmbodiedError::Transport(format!("bot.patch '{bot_id}' failed: {err}")))
    }

    async fn emit_signal(&self, name: &str, payload: Value) -> Result<()> {
        self.omachine
            .signals()
            .emit(&SignalEmitRequest::new(name, payload))
            .await
            .map(|_| ())
            .map_err(|err| EmbodiedError::Transport(format!("signal.emit '{name}' failed: {err}")))
    }

    async fn upload_blob(
        &self,
        bytes: Bytes,
        mime: String,
        name: Option<String>,
        cancel: &CancelToken,
    ) -> Result<UploadedBlob> {
        <OMachineClient as BlobBridge>::upload_blob(&self.omachine, bytes, mime, name, cancel).await
    }

    async fn download_blob(&self, id: &BlobId, max_bytes: u64) -> Result<DownloadedBlob> {
        let blobs = self.omachine.blobs();
        let meta = blobs
            .head(id)
            .await
            .map_err(|err| map_blob_error(id, err))?;
        if meta.size_bytes > max_bytes {
            return Err(EmbodiedError::LimitExceeded(format!(
                "blob '{id}' is {} bytes, exceeding the {max_bytes}-byte limit",
                meta.size_bytes
            )));
        }
        let file = blobs
            .download(id)
            .await
            .map_err(|err| map_blob_error(id, err))?;
        let actual_size = u64::try_from(file.bytes.len()).unwrap_or(u64::MAX);
        if actual_size > max_bytes {
            return Err(EmbodiedError::LimitExceeded(format!(
                "blob '{id}' is {actual_size} bytes, exceeding the {max_bytes}-byte limit"
            )));
        }
        Ok(DownloadedBlob {
            blob_id: id.clone(),
            mime: meta.mime,
            name: meta.name,
            size_bytes: actual_size,
            bytes: file.bytes,
        })
    }

    async fn upload_skill_blob(&self, content: &str, path_name: &str) -> Result<BlobId> {
        let mime = skill_file_mime(path_name);
        let blob = BlobData::new(
            mime.to_owned(),
            Some(path_name.to_owned()),
            Bytes::from(content.as_bytes().to_vec()),
        );
        let receipt =
            self.omachine.blobs().upload(blob).await.map_err(|err| {
                EmbodiedError::Transport(format!("skill blob upload failed: {err}"))
            })?;
        Ok(receipt.id)
    }

    async fn sync_capabilities(&self, groups: Vec<CapabilityGroup>) -> Result<()> {
        let Some(sender) = self.current_sender() else {
            return Ok(());
        };
        sender
            .sync_capabilities(groups)
            .await
            .map_err(|err| EmbodiedError::Transport(format!("capabilities_sync failed: {err}")))
    }

    async fn sync_skills(&self, skills: Vec<RemoteSkillSpec>) -> Result<()> {
        let Some(sender) = self.current_sender() else {
            return Ok(());
        };
        sender
            .sync_skills(skills)
            .await
            .map_err(|err| EmbodiedError::Transport(format!("skills_sync failed: {err}")))
    }
}

fn skill_file_mime(path_name: &str) -> &'static str {
    let ext = path_name
        .rsplit('.')
        .next()
        .filter(|e| e.len() < path_name.len())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("md" | "markdown") => "text/markdown",
        Some("py") => "text/x-python",
        Some("sh" | "bash" | "zsh") => "text/x-shellscript",
        Some("json") => "application/json",
        Some("toml") => "application/toml",
        Some("yaml" | "yml") => "application/yaml",
        Some("js" | "mjs" | "cjs") => "text/javascript",
        Some("ts" | "mts") => "text/typescript",
        _ => "text/plain",
    }
}

pub(crate) fn system_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

fn map_blob_error(id: &BlobId, err: GatewayError) -> EmbodiedError {
    match err {
        GatewayError::NotFound(_) => EmbodiedError::NotFound(format!("blob '{id}' not found")),
        GatewayError::InvalidArgument(msg) => EmbodiedError::InvalidArgument(msg),
        GatewayError::Unauthorized(msg) | GatewayError::Forbidden(msg) => {
            EmbodiedError::Unauthorized(format!("blob '{id}' access denied: {msg}"))
        }
        GatewayError::PayloadTooLarge { max_bytes } => EmbodiedError::LimitExceeded(format!(
            "blob '{id}' exceeds transport limit of {max_bytes} bytes"
        )),
        other => {
            EmbodiedError::TemporarilyUnavailable(format!("failed to fetch blob '{id}': {other}"))
        }
    }
}
