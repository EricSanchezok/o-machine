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
use sdk::{CancelToken, ExtensionSender, OMachineClient};

use crate::blob_bridge::{BlobBridge, UploadedBlob};
use crate::contract::{EmbodiedError, LABEL_EMBODIED_BODY, Result, signal_name};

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

    /// Resolves one explicitly supplied declarative document.
    async fn read_json_blob(&self, id: &str) -> Result<Value>;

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
            .map_err(|err| EmbodiedError::Transport(format!("bot.talk '{bot_id}' failed: {err}")))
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

    async fn read_json_blob(&self, id: &str) -> Result<Value> {
        const LIMIT: u64 = 2 * 1024 * 1024;
        let invalid = || {
            EmbodiedError::InvalidArgument(
                "Supply an accessible JSON document of at most 2 MiB.".to_owned(),
            )
        };
        let id = BlobId::new(id).map_err(|_| invalid())?;
        let blobs = self.omachine.blobs();
        let meta = blobs.head(&id).await.map_err(|_| invalid())?;
        if meta.size_bytes > LIMIT {
            return Err(invalid());
        }
        let file = blobs.download(&id).await.map_err(|_| invalid())?;
        if file.bytes.len() as u64 > LIMIT {
            return Err(invalid());
        }
        serde_json::from_slice(&file.bytes).map_err(|_| invalid())
    }

    async fn upload_skill_blob(&self, content: &str, path_name: &str) -> Result<BlobId> {
        let blob = BlobData::new(
            "text/markdown".to_owned(),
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

pub(crate) fn system_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}
