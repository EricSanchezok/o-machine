// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Kernel built-in orchestration and communication capabilities:
//! - `Foreground`-exclusive: `spawn`, `stop`, `close`, `send`
//! - `Both` (Foreground + Bots): `talk`, `query_bots` (paired with `read_blob` from `capability/`).

use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use async_trait::async_trait;
use proto::capability::{CapabilityExposure, CapabilitySpec, InterruptPolicy};
use proto::event::{AssistantTurn, EventKind, Part, Priority, Source};
use proto::{SourceId, Value};
use serde_json::json;

use crate::bot::BotPool;
use crate::capability::{Caller, Capability, InvokeContext, ReadBlobCapability};
use crate::error::{KernelError, Result};
use crate::gateway::Gateway;
use crate::runtime::{Envelope, PriorityInbox, prepend_attribution};
use crate::store::{BotCursor, BotQuery, BotStatus, EventStore, NewEvent, pin_event_blobs};

/// Assembles all 7 `"kernel"` built-in `(CapabilityExposure, Arc<dyn Capability>)` pairs.
pub(crate) fn build_kernel_builtins(
    bots: &Arc<BotPool>,
    foreground_inbox: &Arc<PriorityInbox>,
    events: &Arc<dyn EventStore>,
    gateway: &Arc<Gateway>,
    max_inline_bytes: Arc<AtomicUsize>,
) -> Vec<(CapabilityExposure, Arc<dyn Capability>)> {
    vec![
        (
            CapabilityExposure::Foreground,
            Arc::new(SpawnCapability::new(Arc::clone(bots))),
        ),
        (
            CapabilityExposure::Foreground,
            Arc::new(StopCapability::new(Arc::clone(bots))),
        ),
        (
            CapabilityExposure::Foreground,
            Arc::new(CloseCapability::new(Arc::clone(bots))),
        ),
        (
            CapabilityExposure::Foreground,
            Arc::new(SendCapability::new(Arc::clone(events), Arc::clone(gateway))),
        ),
        (
            CapabilityExposure::Both,
            Arc::new(TalkCapability::new(
                Arc::clone(bots),
                Arc::clone(foreground_inbox),
            )),
        ),
        (
            CapabilityExposure::Both,
            Arc::new(QueryBotsCapability::new(Arc::clone(bots))),
        ),
        (
            CapabilityExposure::Both,
            Arc::new(ReadBlobCapability::new(max_inline_bytes)),
        ),
    ]
}

struct SpawnCapability {
    spec: CapabilitySpec,
    bots: Arc<BotPool>,
}

impl SpawnCapability {
    const NAME: &'static str = "spawn";

    fn new(bots: Arc<BotPool>) -> Self {
        Self {
            spec: CapabilitySpec {
                name: Self::NAME.to_owned(),
                description: "Create a persistent specialist Bot with role and optional instructions/initial message".to_owned(),
                params_schema: json!({
                    "type": "object",
                    "required": ["name", "role"],
                    "properties": {
                        "name": { "type": "string", "description": "Short handle (e.g. 'mc-companion')" },
                        "role": { "type": "string", "description": "One-sentence responsibility summary" },
                        "instructions": { "type": "string", "description": "Detailed behavioral/domain system prompt" },
                        "message": { "type": "string", "description": "Optional initial task message delivered immediately" }
                    }
                }),
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
            },
            bots,
        }
    }
}

#[async_trait]
impl Capability for SpawnCapability {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, args: Value, _ctx: InvokeContext) -> Result<Vec<Part>> {
        let name = required_str(&args, "name")?.to_owned();
        let role = required_str(&args, "role")?.to_owned();
        let instructions = args
            .get("instructions")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let message = args
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_owned);

        let record = self.bots.spawn(name, role, instructions, message).await?;
        Ok(vec![Part::text(
            json!({
                "bot_id": record.id,
                "name": record.name,
                "status": record.status,
            })
            .to_string(),
        )])
    }
}

struct StopCapability {
    spec: CapabilitySpec,
    bots: Arc<BotPool>,
}

impl StopCapability {
    const NAME: &'static str = "stop";

    fn new(bots: Arc<BotPool>) -> Self {
        Self {
            spec: CapabilitySpec {
                name: Self::NAME.to_owned(),
                description:
                    "Interrupt a Bot's currently active run while preserving its identity and memory"
                        .to_owned(),
                params_schema: json!({
                    "type": "object",
                    "required": ["bot_id"],
                    "properties": { "bot_id": { "type": "string" } }
                }),
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
            },
            bots,
        }
    }
}

#[async_trait]
impl Capability for StopCapability {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, args: Value, _ctx: InvokeContext) -> Result<Vec<Part>> {
        let bot_id = BotPool::parse_bot_id(required_str(&args, "bot_id")?)?;
        let stopped = self.bots.stop(&bot_id).await?;
        Ok(vec![Part::text(
            json!({ "bot_id": bot_id, "stopped": stopped }).to_string(),
        )])
    }
}

struct CloseCapability {
    spec: CapabilitySpec,
    bots: Arc<BotPool>,
}

impl CloseCapability {
    const NAME: &'static str = "close";

    fn new(bots: Arc<BotPool>) -> Self {
        Self {
            spec: CapabilitySpec {
                name: Self::NAME.to_owned(),
                description:
                    "Retire a Bot, stopping any active run and soft-archiving it out of the live roster"
                        .to_owned(),
                params_schema: json!({
                    "type": "object",
                    "required": ["bot_id"],
                    "properties": { "bot_id": { "type": "string" } }
                }),
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
            },
            bots,
        }
    }
}

#[async_trait]
impl Capability for CloseCapability {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, args: Value, _ctx: InvokeContext) -> Result<Vec<Part>> {
        let bot_id = BotPool::parse_bot_id(required_str(&args, "bot_id")?)?;
        let closed = self.bots.close(&bot_id).await?;
        Ok(vec![Part::text(
            json!({ "bot_id": closed.id, "status": closed.status }).to_string(),
        )])
    }
}

struct SendCapability {
    spec: CapabilitySpec,
    events: Arc<dyn EventStore>,
    gateway: Arc<Gateway>,
}

impl SendCapability {
    const NAME: &'static str = "send";

    fn new(events: Arc<dyn EventStore>, gateway: Arc<Gateway>) -> Self {
        Self {
            spec: CapabilitySpec {
                name: Self::NAME.to_owned(),
                description:
                    "Deliver an authoritative outbound message to an external human channel Source"
                        .to_owned(),
                params_schema: json!({
                    "type": "object",
                    "required": ["target", "parts"],
                    "properties": {
                        "target": {
                            "description": "Destination channel SourceId string (e.g. 'tg:chat1') or Source object",
                            "oneOf": [
                                { "type": "string" },
                                { "type": "object" }
                            ]
                        },
                        "parts": {
                            "type": "array",
                            "minItems": 1,
                            "description": "Non-empty array of multimodal message Part objects",
                            "items": {
                                "oneOf": [
                                    {
                                        "type": "object",
                                        "required": ["type", "text"],
                                        "properties": {
                                            "type": { "const": "text" },
                                            "text": { "type": "string" }
                                        }
                                    },
                                    {
                                        "type": "object",
                                        "required": ["type", "id", "mime"],
                                        "properties": {
                                            "type": { "const": "blob" },
                                            "id": { "type": "string" },
                                            "mime": { "type": "string" },
                                            "name": { "type": "string" }
                                        }
                                    },
                                    {
                                        "type": "object",
                                        "required": ["type", "kind", "payload"],
                                        "properties": {
                                            "type": { "const": "data" },
                                            "kind": { "type": "string" },
                                            "payload": {}
                                        }
                                    }
                                ]
                            }
                        }
                    }
                }),
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
            },
            events,
            gateway,
        }
    }

    fn resolve_target(&self, raw: Value) -> Result<Source> {
        if let Some(id_str) = raw.as_str() {
            let sid = SourceId::new(id_str.trim())?;
            if let Some(found) = self.gateway.active_sources().iter().find(|s| s.id == sid) {
                return Ok(found.clone());
            }
            let inferred_kind = sid
                .as_str()
                .split(':')
                .next()
                .filter(|k| !k.is_empty())
                .unwrap_or("channel")
                .to_owned();
            return Ok(Source::new(sid, inferred_kind));
        }
        serde_json::from_value(raw)
            .map_err(|e| KernelError::InvalidArgument(format!("invalid 'target': {e}")))
    }
}

#[async_trait]
impl Capability for SendCapability {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, args: Value, ctx: InvokeContext) -> Result<Vec<Part>> {
        let target_val = args
            .get("target")
            .cloned()
            .ok_or_else(|| KernelError::InvalidArgument("missing field 'target'".to_owned()))?;
        let target = self.resolve_target(target_val)?;

        let parts_val = args
            .get("parts")
            .cloned()
            .ok_or_else(|| KernelError::InvalidArgument("missing field 'parts'".to_owned()))?;
        let parts: Vec<Part> = serde_json::from_value(parts_val)
            .map_err(|e| KernelError::InvalidArgument(format!("invalid 'parts': {e}")))?;
        if parts.is_empty() {
            return Err(KernelError::InvalidArgument(
                "'parts' must not be empty".to_owned(),
            ));
        }

        let kind = EventKind::Assistant(AssistantTurn {
            parts,
            reasoning: Vec::new(),
            calls: Vec::new(),
        });
        pin_event_blobs(ctx.blobs.as_ref(), &kind).await?;

        let event = self
            .events
            .append(NewEvent::channel(
                target.id.clone(),
                Some(target.clone()),
                kind,
                None,
            ))
            .await?
            .into_event();
        let delivered_sessions = self.gateway.push_channel_event(&event);

        Ok(vec![Part::text(
            json!({
                "event_id": event.id,
                "delivered_to": target.id,
                "delivered_sessions": delivered_sessions,
            })
            .to_string(),
        )])
    }
}

struct TalkCapability {
    spec: CapabilitySpec,
    bots: Arc<BotPool>,
    foreground_inbox: Arc<PriorityInbox>,
}

impl TalkCapability {
    const NAME: &'static str = "talk";

    fn new(bots: Arc<BotPool>, foreground_inbox: Arc<PriorityInbox>) -> Self {
        Self {
            spec: CapabilitySpec {
                name: Self::NAME.to_owned(),
                description:
                    "Send an asynchronous message to a Bot ('<bot_id>' or 'bot:<bot_id>') or to 'foreground'"
                        .to_owned(),
                params_schema: json!({
                    "type": "object",
                    "required": ["to", "message"],
                    "properties": {
                        "to": { "type": "string", "description": "'foreground' or target '<bot_id>'" },
                        "message": { "type": "string" },
                        "priority": { "type": "string", "enum": ["low", "normal", "high", "urgent"] }
                    }
                }),
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
            },
            bots,
            foreground_inbox,
        }
    }
}

#[async_trait]
impl Capability for TalkCapability {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, args: Value, ctx: InvokeContext) -> Result<Vec<Part>> {
        let to = required_str(&args, "to")?;
        let message = required_str(&args, "message")?.to_owned();
        let priority = match args.get("priority") {
            Some(Value::Null) | None => Priority::Normal,
            Some(v) => serde_json::from_value(v.clone())
                .map_err(|e| KernelError::InvalidArgument(format!("invalid 'priority': {e}")))?,
        };

        if to.trim() == "foreground" {
            let Caller::Bot { id, name, .. } = &ctx.caller else {
                return Err(KernelError::InvalidArgument(
                    "foreground cannot talk to 'foreground'".to_owned(),
                ));
            };
            let trimmed = message.trim();
            if trimmed.is_empty() {
                return Err(KernelError::InvalidArgument(
                    "talk 'message' must not be empty".to_owned(),
                ));
            }
            let mut source = Source::new(SourceId::new(format!("bot:{id}"))?, "bot");
            source.meta.insert("bot_name".to_owned(), json!(name));
            let header = format!("[from: bot:{id} ({name})]");
            self.foreground_inbox.deliver(Envelope {
                source: Some(source),
                parts: prepend_attribution(&header, vec![Part::text(trimmed)]),
                priority,
                channel_event_id: None,
                hop: 0,
            })?;
            return Ok(vec![Part::text(
                json!({ "to": "foreground", "status": "delivered", "priority": priority })
                    .to_string(),
            )]);
        }

        let bot_id = BotPool::parse_bot_id(to)?;
        self.bots
            .talk(&ctx.caller, &bot_id, message, priority)
            .await?;
        Ok(vec![Part::text(
            json!({ "to": bot_id, "status": "delivered", "priority": priority }).to_string(),
        )])
    }
}

struct QueryBotsCapability {
    spec: CapabilitySpec,
    bots: Arc<BotPool>,
}

impl QueryBotsCapability {
    const NAME: &'static str = "query_bots";

    fn new(bots: Arc<BotPool>) -> Self {
        Self {
            spec: CapabilitySpec {
                name: Self::NAME.to_owned(),
                description:
                    "Inspect a specific Bot by bot_id or search/paginate Bots by status and keyword"
                        .to_owned(),
                params_schema: json!({
                    "type": "object",
                    "properties": {
                        "bot_id": { "type": "string" },
                        "status": { "type": "string", "enum": ["idle", "running", "failed", "cancelled", "closed"] },
                        "keyword": { "type": "string" },
                        "cursor": {
                            "type": "object",
                            "properties": {
                                "updated_at": { "type": "integer" },
                                "id": { "type": "string" }
                            }
                        },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 100 }
                    }
                }),
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
            },
            bots,
        }
    }
}

#[async_trait]
impl Capability for QueryBotsCapability {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, args: Value, _ctx: InvokeContext) -> Result<Vec<Part>> {
        if let Some(raw_id) = args.get("bot_id").and_then(Value::as_str)
            && !raw_id.trim().is_empty()
        {
            let id = BotPool::parse_bot_id(raw_id)?;
            let record = self
                .bots
                .get(&id)
                .await?
                .ok_or(KernelError::BotNotFound(id))?;
            return Ok(vec![Part::text(
                serde_json::to_string(&record).unwrap_or_else(|_| "{}".to_owned()),
            )]);
        }

        let status = match args.get("status") {
            Some(Value::Null) | None => None,
            Some(v) => Some(
                serde_json::from_value::<BotStatus>(v.clone())
                    .map_err(|e| KernelError::InvalidArgument(format!("invalid 'status': {e}")))?,
            ),
        };
        let keyword = args
            .get("keyword")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let cursor = match args.get("cursor") {
            Some(Value::Null) | None => None,
            Some(v) => Some(
                serde_json::from_value::<BotCursor>(v.clone())
                    .map_err(|e| KernelError::InvalidArgument(format!("invalid 'cursor': {e}")))?,
            ),
        };
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(20)
            .clamp(1, 100);

        let page = self
            .bots
            .query(&BotQuery {
                status,
                keyword,
                cursor,
                limit,
            })
            .await?;
        Ok(vec![Part::text(
            serde_json::to_string(&page).unwrap_or_else(|_| "{}".to_owned()),
        )])
    }
}

fn required_str<'a>(args: &'a Value, field: &str) -> Result<&'a str> {
    args.get(field)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| KernelError::InvalidArgument(format!("missing non-empty string '{field}'")))
}
