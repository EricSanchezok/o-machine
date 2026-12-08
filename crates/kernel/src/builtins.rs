// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Kernel built-in orchestration, skill-read, and communication capabilities:
//! - `Foreground`-exclusive: `spawn`, `patch_bot`, `stop`, `close`, `send`
//! - `Bot`-exclusive: `read_skill` (read-only fallback symmetric with `read_blob`)
//! - `Both` (Foreground + Bots): `talk`, `query_bots`, `read_blob`.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Weak};

use async_trait::async_trait;
use proto::capability::{
    AgentExposure, CapabilitySpec, InterruptPolicy, KERNEL_GROUP_NAME, is_valid_group_name,
};
use proto::control::BotSpawnRequest;
use proto::event::{AssistantTurn, EventKind, Part, Priority, Source};
use proto::identity::FieldPatch;
use proto::policy::{BotPolicyLayer, MOUNT_POLICY_LAYER, PolicyRule};
use proto::skill::is_valid_skill_name;
use proto::{CapabilityOutput, ReasoningEffort, SourceId, Value};
use serde_json::json;

use crate::bot::{BotPool, BotSender};
use crate::capability::{Caller, Capability, InvokeContext, ReadBlobCapability};
use crate::error::{KernelError, Result};
use crate::gateway::Gateway;
use crate::runtime::{Envelope, PriorityInbox, prepend_attribution, validate_non_empty_parts};
use crate::skill::SkillRegistry;
use crate::store::{
    BotCursor, BotPatch, BotPolicy, BotPolicyPatch, BotQuery, BotStatus, EventStore, NewEvent,
    pin_event_blobs,
};

/// Assembles all 9 `"kernel"` built-in `(AgentExposure, Arc<dyn Capability>)` pairs.
///
/// Built-ins hold [`Weak`] references back to [`BotPool`], [`SkillRegistry`], and [`Gateway`] so
/// `CapabilityRegistry` never forms strong `Arc` reference cycles with the kernel subsystems that
/// own it.
pub(crate) fn build_kernel_builtins(
    bots: &Arc<BotPool>,
    skills: &Arc<SkillRegistry>,
    foreground_inbox: &Arc<PriorityInbox>,
    events: &Arc<dyn EventStore>,
    gateway: &Arc<Gateway>,
    max_inline_bytes: Arc<AtomicUsize>,
) -> Vec<(AgentExposure, Arc<dyn Capability>)> {
    vec![
        (
            AgentExposure::Foreground,
            Arc::new(SpawnCapability::new(Arc::downgrade(bots))),
        ),
        (
            AgentExposure::Foreground,
            Arc::new(PatchBotCapability::new(Arc::downgrade(bots))),
        ),
        (
            AgentExposure::Foreground,
            Arc::new(StopCapability::new(Arc::downgrade(bots))),
        ),
        (
            AgentExposure::Foreground,
            Arc::new(CloseCapability::new(Arc::downgrade(bots))),
        ),
        (
            AgentExposure::Foreground,
            Arc::new(SendCapability::new(
                Arc::clone(events),
                Arc::downgrade(gateway),
            )),
        ),
        (
            AgentExposure::Bot,
            Arc::new(ReadSkillCapability::new(
                Arc::downgrade(skills),
                Arc::clone(&max_inline_bytes),
            )),
        ),
        (
            AgentExposure::Both,
            Arc::new(TalkCapability::new(
                Arc::downgrade(bots),
                Arc::clone(foreground_inbox),
            )),
        ),
        (
            AgentExposure::Both,
            Arc::new(QueryBotsCapability::new(Arc::downgrade(bots))),
        ),
        (
            AgentExposure::Both,
            Arc::new(ReadBlobCapability::new(max_inline_bytes)),
        ),
    ]
}

fn upgrade_bots(weak: &Weak<BotPool>) -> Result<Arc<BotPool>> {
    weak.upgrade().ok_or(KernelError::ShuttingDown)
}

fn upgrade_skills(weak: &Weak<SkillRegistry>) -> Result<Arc<SkillRegistry>> {
    weak.upgrade().ok_or(KernelError::ShuttingDown)
}

fn upgrade_gateway(weak: &Weak<Gateway>) -> Result<Arc<Gateway>> {
    weak.upgrade().ok_or(KernelError::ShuttingDown)
}

struct SpawnCapability {
    spec: CapabilitySpec,
    bots: Weak<BotPool>,
}

impl SpawnCapability {
    const NAME: &'static str = "spawn";

    fn new(bots: Weak<BotPool>) -> Self {
        Self {
            spec: CapabilitySpec {
                name: Self::NAME.to_owned(),
                description: "Create a persistent specialist Bot with role and optional instructions, mounted capability groups, mounted skills, model route, reasoning_effort, coordinate labels, or initial multimodal parts".to_owned(),
                params_schema: json!({
                    "type": "object",
                    "required": ["name", "role"],
                    "properties": {
                        "name": { "type": "string", "description": "Short handle (e.g. 'mc-companion')" },
                        "role": { "type": "string", "description": "One-sentence responsibility summary" },
                        "instructions": { "type": "string", "description": "Detailed behavioral/domain system prompt" },
                        "groups": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Optional Zone 0B capability group names to mount in the 'mount' policy layer (kernel built-ins are included automatically; omit to inherit all Bot capabilities)"
                        },
                        "skills": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Optional Zone 0B skill names to mount in the 'mount' policy layer (omit to inherit all Skills)"
                        },
                        "model": {
                            "type": "string",
                            "description": "Optional per-Bot model route alias or provider/model override (omit to inherit default Bot model)"
                        },
                        "reasoning_effort": {
                            "type": "string",
                            "enum": ["off", "low", "medium", "high", "max"],
                            "description": "Optional per-Bot reasoning effort override (omit to inherit default)"
                        },
                        "labels": {
                            "type": "object",
                            "additionalProperties": { "type": "string" },
                            "description": "Optional semantic-free key-value coordinate labels (<=32 entries; lowercase ASCII keys)"
                        },
                        "parts": multimodal_parts_schema("Optional initial multimodal task parts delivered immediately")
                    },
                    "additionalProperties": false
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

    async fn invoke(&self, args: Value, ctx: InvokeContext) -> Result<CapabilityOutput> {
        let name = required_str(&args, "name")?.to_owned();
        let role = required_str(&args, "role")?.to_owned();
        let instructions = args
            .get("instructions")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let model = match args.get("model") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.clone()),
            Some(_) => {
                return Err(KernelError::InvalidArgument(
                    "invalid 'model': expected non-empty string".to_owned(),
                ));
            }
        };
        let reasoning_effort = match args.get("reasoning_effort") {
            None | Some(Value::Null) => None,
            Some(val) => Some(
                serde_json::from_value::<ReasoningEffort>(val.clone()).map_err(|e| {
                    KernelError::InvalidArgument(format!("invalid 'reasoning_effort': {e}"))
                })?,
            ),
        };
        let initial_parts = parse_optional_parts(&args)?;
        let labels = parse_optional_labels_map(&args)?;
        let mount_groups = parse_optional_mount_groups(&args)?;
        let mount_skills = parse_optional_mount_skills(&args)?;
        let policy = if mount_groups.is_some() || mount_skills.is_some() {
            let mut layer = BotPolicyLayer::default();
            if let Some(groups) = mount_groups {
                layer.capabilities = Some(PolicyRule::allow_groups_with_kernel(groups));
            }
            if let Some(skills) = mount_skills {
                layer.skills = Some(PolicyRule::allow_skills(skills));
            }
            let mut layers = BTreeMap::new();
            layers.insert(MOUNT_POLICY_LAYER.to_owned(), layer);
            Some(BotPolicy {
                layers,
                ..BotPolicy::default()
            })
        } else {
            None
        };

        let bots = upgrade_bots(&self.bots)?;
        let sender = BotSender::Agent(ctx.caller);
        let record = bots
            .spawn(
                &sender,
                BotSpawnRequest {
                    name,
                    role,
                    instructions,
                    parts: initial_parts,
                    policy,
                    model,
                    reasoning_effort,
                    labels,
                },
            )
            .await?;
        Ok(CapabilityOutput::text(
            json!({
                "bot_id": record.id,
                "name": record.name,
                "role": record.role,
                "model": record.model,
                "reasoning_effort": record.reasoning_effort,
                "labels": record.labels,
                "status": record.status,
                "policy": record.policy,
            })
            .to_string(),
        ))
    }
}

struct PatchBotCapability {
    spec: CapabilitySpec,
    bots: Weak<BotPool>,
}

impl PatchBotCapability {
    const NAME: &'static str = "patch_bot";

    fn new(bots: Weak<BotPool>) -> Self {
        Self {
            spec: CapabilitySpec {
                name: Self::NAME.to_owned(),
                description: "Partially update an existing Bot's name, role, instructions, model, reasoning_effort, labels, mounted capability groups, or mounted skills (changes persist immediately and apply on its next run)".to_owned(),
                params_schema: json!({
                    "type": "object",
                    "required": ["bot_id"],
                    "properties": {
                        "bot_id": { "type": "string", "description": "Target persistent BotId" },
                        "name": { "type": "string", "description": "Replacement short handle" },
                        "role": { "type": "string", "description": "Replacement one-sentence responsibility summary" },
                        "instructions": {
                            "type": ["string", "null"],
                            "description": "Replacement domain system prompt, or null to clear"
                        },
                        "groups": {
                            "type": ["array", "null"],
                            "items": { "type": "string" },
                            "description": "Replacement Zone 0B capability group names for the 'mount' policy layer (includes kernel built-ins automatically), or null to clear the capability mount restriction"
                        },
                        "skills": {
                            "type": ["array", "null"],
                            "items": { "type": "string" },
                            "description": "Replacement Zone 0B skill names for the 'mount' policy layer, or null to clear the skill mount restriction"
                        },
                        "model": {
                            "type": ["string", "null"],
                            "description": "Replacement per-Bot model route alias or provider/model override, or null to clear back to default"
                        },
                        "reasoning_effort": {
                            "type": ["string", "null"],
                            "enum": ["off", "low", "medium", "high", "max", null],
                            "description": "Replacement per-Bot reasoning effort override, or null to clear back to default"
                        },
                        "labels": {
                            "type": "object",
                            "additionalProperties": { "type": ["string", "null"] },
                            "description": "Partial label updates: string upserts key, null deletes key"
                        }
                    },
                    "additionalProperties": false
                }),
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
            },
            bots,
        }
    }
}

#[async_trait]
impl Capability for PatchBotCapability {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, args: Value, ctx: InvokeContext) -> Result<CapabilityOutput> {
        let bot_id = BotPool::parse_bot_id(required_str(&args, "bot_id")?)?;
        let name = parse_optional_string(&args, "name")?;
        let role = parse_optional_string(&args, "role")?;
        let instructions = parse_string_field_patch(&args, "instructions")?;
        let model = parse_string_field_patch(&args, "model")?;
        let reasoning_effort = match args.get("reasoning_effort") {
            None => FieldPatch::Unchanged,
            Some(Value::Null) => FieldPatch::Clear,
            Some(val) => FieldPatch::Set(
                serde_json::from_value::<ReasoningEffort>(val.clone()).map_err(|e| {
                    KernelError::InvalidArgument(format!("invalid 'reasoning_effort': {e}"))
                })?,
            ),
        };
        let labels = parse_optional_label_patch_map(&args)?;
        let groups_patch = parse_mount_field_patch(args.get("groups"), parse_group_name_list)?;
        let skills_patch = parse_mount_field_patch(args.get("skills"), parse_skill_name_list)?;
        let bots = upgrade_bots(&self.bots)?;
        let policy = build_mount_policy_patch(&bots, &bot_id, groups_patch, skills_patch).await?;

        let patch = BotPatch {
            name,
            role,
            instructions,
            policy,
            model,
            reasoning_effort,
            labels,
        };
        let sender = BotSender::Agent(ctx.caller);
        let updated = bots.patch(&sender, &bot_id, patch).await?;
        Ok(CapabilityOutput::text(
            json!({
                "bot_id": updated.id,
                "name": updated.name,
                "role": updated.role,
                "instructions": updated.instructions,
                "model": updated.model,
                "reasoning_effort": updated.reasoning_effort,
                "labels": updated.labels,
                "status": updated.status,
                "policy": updated.policy,
            })
            .to_string(),
        ))
    }
}

struct StopCapability {
    spec: CapabilitySpec,
    bots: Weak<BotPool>,
}

impl StopCapability {
    const NAME: &'static str = "stop";

    fn new(bots: Weak<BotPool>) -> Self {
        Self {
            spec: CapabilitySpec {
                name: Self::NAME.to_owned(),
                description:
                    "Interrupt a Bot's currently active run while preserving its identity and memory"
                        .to_owned(),
                params_schema: json!({
                    "type": "object",
                    "required": ["bot_id"],
                    "properties": { "bot_id": { "type": "string" } },
                    "additionalProperties": false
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

    async fn invoke(&self, args: Value, _ctx: InvokeContext) -> Result<CapabilityOutput> {
        let bot_id = BotPool::parse_bot_id(required_str(&args, "bot_id")?)?;
        let stopped = upgrade_bots(&self.bots)?.stop(&bot_id).await?;
        Ok(CapabilityOutput::text(
            json!({ "bot_id": bot_id, "stopped": stopped }).to_string(),
        ))
    }
}

struct CloseCapability {
    spec: CapabilitySpec,
    bots: Weak<BotPool>,
}

impl CloseCapability {
    const NAME: &'static str = "close";

    fn new(bots: Weak<BotPool>) -> Self {
        Self {
            spec: CapabilitySpec {
                name: Self::NAME.to_owned(),
                description:
                    "Retire a Bot, stopping any active run and soft-archiving it out of the live roster"
                        .to_owned(),
                params_schema: json!({
                    "type": "object",
                    "required": ["bot_id"],
                    "properties": { "bot_id": { "type": "string" } },
                    "additionalProperties": false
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

    async fn invoke(&self, args: Value, _ctx: InvokeContext) -> Result<CapabilityOutput> {
        let bot_id = BotPool::parse_bot_id(required_str(&args, "bot_id")?)?;
        let closed = upgrade_bots(&self.bots)?.close(&bot_id).await?;
        Ok(CapabilityOutput::text(
            json!({ "bot_id": closed.id, "status": closed.status }).to_string(),
        ))
    }
}

struct SendCapability {
    spec: CapabilitySpec,
    events: Arc<dyn EventStore>,
    gateway: Weak<Gateway>,
}

impl SendCapability {
    const NAME: &'static str = "send";

    fn new(events: Arc<dyn EventStore>, gateway: Weak<Gateway>) -> Self {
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
                        "parts": multimodal_parts_schema("Non-empty array of multimodal message Part objects")
                    },
                    "additionalProperties": false
                }),
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
            },
            events,
            gateway,
        }
    }

    fn resolve_target(gateway: &Gateway, raw: Value) -> Result<Source> {
        if let Some(id_str) = raw.as_str() {
            let sid = SourceId::new(id_str.trim())?;
            if let Some(found) = gateway.active_sources().iter().find(|s| s.id == sid) {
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

    async fn invoke(&self, args: Value, ctx: InvokeContext) -> Result<CapabilityOutput> {
        let gateway = upgrade_gateway(&self.gateway)?;
        let target_val = args
            .get("target")
            .cloned()
            .ok_or_else(|| KernelError::InvalidArgument("missing field 'target'".to_owned()))?;
        let target = Self::resolve_target(&gateway, target_val)?;

        let parts = parse_required_parts(&args)?;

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
        let delivered_sessions = gateway.push_channel_event(&event);

        Ok(CapabilityOutput::text(
            json!({
                "event_id": event.id,
                "delivered_to": target.id,
                "delivered_sessions": delivered_sessions,
            })
            .to_string(),
        ))
    }
}

struct TalkCapability {
    spec: CapabilitySpec,
    bots: Weak<BotPool>,
    foreground_inbox: Arc<PriorityInbox>,
}

impl TalkCapability {
    const NAME: &'static str = "talk";

    fn new(bots: Weak<BotPool>, foreground_inbox: Arc<PriorityInbox>) -> Self {
        Self {
            spec: CapabilitySpec {
                name: Self::NAME.to_owned(),
                description:
                    "Send an asynchronous multimodal message to a Bot ('<bot_id>' or 'bot:<bot_id>') or to 'foreground'"
                        .to_owned(),
                params_schema: json!({
                    "type": "object",
                    "required": ["to", "parts"],
                    "properties": {
                        "to": { "type": "string", "description": "'foreground' or target '<bot_id>'" },
                        "parts": multimodal_parts_schema("Non-empty array of multimodal message Part objects"),
                        "priority": { "type": "string", "enum": ["low", "normal", "high", "urgent"] }
                    },
                    "additionalProperties": false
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

    async fn invoke(&self, args: Value, ctx: InvokeContext) -> Result<CapabilityOutput> {
        let to = required_str(&args, "to")?;
        let parts = parse_required_parts(&args)?;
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
            let mut source = Source::new(SourceId::new(format!("bot:{id}"))?, "bot");
            source.meta.insert("bot_name".to_owned(), json!(name));
            let header = format!("[from: bot:{id} ({name})]");
            self.foreground_inbox.deliver(Envelope {
                source: Some(source),
                parts: prepend_attribution(&header, parts),
                priority,
                channel_event_id: None,
                idempotency_key: None,
                hop: 0,
            })?;
            return Ok(CapabilityOutput::text(
                json!({ "to": "foreground", "status": "delivered", "priority": priority })
                    .to_string(),
            ));
        }

        let bot_id = BotPool::parse_bot_id(to)?;
        let sender = BotSender::Agent(ctx.caller);
        let _ = upgrade_bots(&self.bots)?
            .talk(&sender, &bot_id, parts, priority, None)
            .await?;
        Ok(CapabilityOutput::text(
            json!({ "to": bot_id, "status": "delivered", "priority": priority }).to_string(),
        ))
    }
}

struct QueryBotsCapability {
    spec: CapabilitySpec,
    bots: Weak<BotPool>,
}

impl QueryBotsCapability {
    const NAME: &'static str = "query_bots";

    fn new(bots: Weak<BotPool>) -> Self {
        Self {
            spec: CapabilitySpec {
                name: Self::NAME.to_owned(),
                description:
                    "Inspect a specific Bot by bot_id or search/paginate Bots by status, in_roster, labels, and keyword"
                        .to_owned(),
                params_schema: json!({
                    "type": "object",
                    "properties": {
                        "bot_id": { "type": "string" },
                        "status": { "type": "string", "enum": ["idle", "running", "failed", "cancelled", "closed"] },
                        "in_roster": { "type": "boolean", "description": "Optional filter on Foreground roster visibility" },
                        "keyword": { "type": "string" },
                        "labels": {
                            "type": "object",
                            "additionalProperties": { "type": "string" },
                            "description": "Optional exact-match AND label selector"
                        },
                        "cursor": {
                            "type": "object",
                            "required": ["updated_at", "id"],
                            "properties": {
                                "updated_at": { "type": "integer" },
                                "id": { "type": "string" }
                            },
                            "additionalProperties": false
                        },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 100 }
                    },
                    "additionalProperties": false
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

    async fn invoke(&self, args: Value, _ctx: InvokeContext) -> Result<CapabilityOutput> {
        let bots = upgrade_bots(&self.bots)?;
        if let Some(raw_id) = args.get("bot_id").and_then(Value::as_str)
            && !raw_id.trim().is_empty()
        {
            let id = BotPool::parse_bot_id(raw_id)?;
            let record = bots.get(&id).await?.ok_or(KernelError::BotNotFound(id))?;
            return Ok(CapabilityOutput::text(
                serde_json::to_string(&record).unwrap_or_else(|_| "{}".to_owned()),
            ));
        }

        let status = match args.get("status") {
            Some(Value::Null) | None => None,
            Some(v) => Some(
                serde_json::from_value::<BotStatus>(v.clone())
                    .map_err(|e| KernelError::InvalidArgument(format!("invalid 'status': {e}")))?,
            ),
        };
        let in_roster = match args.get("in_roster") {
            Some(Value::Null) | None => None,
            Some(Value::Bool(flag)) => Some(*flag),
            Some(_) => {
                return Err(KernelError::InvalidArgument(
                    "invalid 'in_roster': expected boolean".to_owned(),
                ));
            }
        };
        let keyword = args
            .get("keyword")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let labels = parse_optional_labels_map(&args)?;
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

        let page = bots
            .query(&BotQuery {
                status,
                owner: None,
                in_roster,
                keyword,
                labels,
                cursor,
                limit,
            })
            .await?;
        Ok(CapabilityOutput::text(
            serde_json::to_string(&page).unwrap_or_else(|_| "{}".to_owned()),
        ))
    }
}

struct ReadSkillCapability {
    spec: CapabilitySpec,
    skills: Weak<SkillRegistry>,
    max_inline_bytes: Arc<AtomicUsize>,
}

impl ReadSkillCapability {
    const NAME: &'static str = "read_skill";

    fn new(skills: Weak<SkillRegistry>, max_inline_bytes: Arc<AtomicUsize>) -> Self {
        Self {
            spec: CapabilitySpec {
                name: Self::NAME.to_owned(),
                description: "Read SKILL.md (default) or a relative UTF-8 file from an allowed Skill along with its file manifest".to_owned(),
                params_schema: json!({
                    "type": "object",
                    "required": ["name"],
                    "properties": {
                        "name": { "type": "string", "description": "Skill name from Available Skills" },
                        "path": { "type": "string", "description": "Optional POSIX relative file path inside the skill (defaults to 'SKILL.md')" }
                    },
                    "additionalProperties": false
                }),
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
            },
            skills,
            max_inline_bytes,
        }
    }
}

#[async_trait]
impl Capability for ReadSkillCapability {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, args: Value, ctx: InvokeContext) -> Result<CapabilityOutput> {
        let raw_name = required_str(&args, "name")?;
        let clean_name = validate_builtin_skill_name(raw_name)?;
        let path = match args.get("path") {
            Some(Value::Null) | None => None,
            Some(Value::String(s)) => Some(s.as_str()),
            Some(_) => {
                return Err(KernelError::InvalidArgument(
                    "invalid 'path': expected string".to_owned(),
                ));
            }
        };

        let skills = upgrade_skills(&self.skills)?;
        ensure_bot_skill_allowed(&ctx, &skills, clean_name)?;

        let max_inline = self.max_inline_bytes.load(Ordering::Acquire).max(256);
        let read_budget = max_inline.saturating_sub(2048).max(max_inline / 2).max(256);
        let loaded = skills.read_file(clean_name, path, read_budget).await?;

        Ok(CapabilityOutput::text(
            json!({
                "skill": loaded.skill,
                "path": loaded.path,
                "blob_id": loaded.blob_id,
                "size_bytes": loaded.size_bytes,
                "truncated": loaded.truncated,
                "content": loaded.content,
                "files": loaded.files,
            })
            .to_string(),
        ))
    }
}

fn validate_builtin_skill_name(raw: &str) -> Result<&str> {
    let trimmed = raw.trim();
    if !is_valid_skill_name(trimmed) {
        return Err(KernelError::InvalidArgument(format!(
            "invalid skill name '{raw}'"
        )));
    }
    Ok(trimmed)
}

fn ensure_bot_skill_allowed(
    ctx: &InvokeContext,
    skills: &SkillRegistry,
    skill_name: &str,
) -> Result<()> {
    let Some(policy) = ctx.bot_policy.as_deref() else {
        return Ok(());
    };
    let source = skills.get(skill_name).and_then(|rec| rec.source);
    if policy.allows_skill(skill_name, source.as_ref()) {
        Ok(())
    } else {
        Err(KernelError::Unauthorized(format!(
            "skill '{skill_name}' is not permitted by this bot's policy"
        )))
    }
}

fn multimodal_parts_schema(description: &str) -> Value {
    json!({
        "type": "array",
        "minItems": 1,
        "description": description,
        "items": {
            "oneOf": [
                {
                    "type": "object",
                    "required": ["type", "text"],
                    "properties": {
                        "type": { "const": "text" },
                        "text": { "type": "string" }
                    },
                    "additionalProperties": false
                },
                {
                    "type": "object",
                    "required": ["type", "id", "mime"],
                    "properties": {
                        "type": { "const": "blob" },
                        "id": { "type": "string" },
                        "mime": { "type": "string" },
                        "name": { "type": "string" }
                    },
                    "additionalProperties": false
                },
                {
                    "type": "object",
                    "required": ["type", "kind", "payload"],
                    "properties": {
                        "type": { "const": "data" },
                        "kind": { "type": "string" },
                        "payload": {}
                    },
                    "additionalProperties": false
                }
            ]
        }
    })
}

fn parse_required_parts(args: &Value) -> Result<Vec<Part>> {
    let parts_val = args
        .get("parts")
        .cloned()
        .ok_or_else(|| KernelError::InvalidArgument("missing field 'parts'".to_owned()))?;
    let parts: Vec<Part> = serde_json::from_value(parts_val)
        .map_err(|e| KernelError::InvalidArgument(format!("invalid 'parts': {e}")))?;
    validate_non_empty_parts(&parts)?;
    Ok(parts)
}

fn parse_optional_parts(args: &Value) -> Result<Option<Vec<Part>>> {
    match args.get("parts") {
        Some(Value::Null) | None => Ok(None),
        Some(v) => {
            let parts: Vec<Part> = serde_json::from_value(v.clone())
                .map_err(|e| KernelError::InvalidArgument(format!("invalid 'parts': {e}")))?;
            validate_non_empty_parts(&parts)?;
            Ok(Some(parts))
        }
    }
}

enum MountFieldPatch {
    Keep,
    Clear,
    Set(Vec<String>),
}

fn parse_mount_field_patch(
    raw: Option<&Value>,
    parser: fn(&Value) -> Result<Vec<String>>,
) -> Result<MountFieldPatch> {
    match raw {
        None => Ok(MountFieldPatch::Keep),
        Some(Value::Null) => Ok(MountFieldPatch::Clear),
        Some(val) => parser(val).map(MountFieldPatch::Set),
    }
}

async fn build_mount_policy_patch(
    bots: &BotPool,
    bot_id: &proto::BotId,
    groups_patch: MountFieldPatch,
    skills_patch: MountFieldPatch,
) -> Result<Option<BotPolicyPatch>> {
    if matches!(groups_patch, MountFieldPatch::Keep)
        && matches!(skills_patch, MountFieldPatch::Keep)
    {
        return Ok(None);
    }
    let existing = bots
        .get(bot_id)
        .await?
        .ok_or_else(|| KernelError::BotNotFound(bot_id.clone()))?;
    let mut layer = existing
        .policy
        .layers
        .get(MOUNT_POLICY_LAYER)
        .cloned()
        .unwrap_or_default();

    match groups_patch {
        MountFieldPatch::Keep => {}
        MountFieldPatch::Clear => layer.capabilities = None,
        MountFieldPatch::Set(groups) => {
            layer.capabilities = Some(PolicyRule::allow_groups_with_kernel(groups));
        }
    }
    match skills_patch {
        MountFieldPatch::Keep => {}
        MountFieldPatch::Clear => layer.skills = None,
        MountFieldPatch::Set(skills) => {
            layer.skills = Some(PolicyRule::allow_skills(skills));
        }
    }

    let mut layers = BTreeMap::new();
    layers.insert(
        MOUNT_POLICY_LAYER.to_owned(),
        (!layer.is_empty()).then_some(layer),
    );
    Ok(Some(BotPolicyPatch {
        layers,
        ..BotPolicyPatch::default()
    }))
}

fn parse_optional_mount_groups(args: &Value) -> Result<Option<Vec<String>>> {
    match args.get("groups") {
        Some(Value::Null) | None => Ok(None),
        Some(val) => parse_group_name_list(val).map(Some),
    }
}

fn parse_optional_mount_skills(args: &Value) -> Result<Option<Vec<String>>> {
    match args.get("skills") {
        Some(Value::Null) | None => Ok(None),
        Some(val) => parse_skill_name_list(val).map(Some),
    }
}

fn parse_group_name_list(val: &Value) -> Result<Vec<String>> {
    let raw: Vec<String> = serde_json::from_value(val.clone()).map_err(|e| {
        KernelError::InvalidArgument(format!("invalid 'groups': expected string array ({e})"))
    })?;
    let mut out = Vec::with_capacity(raw.len());
    for entry in raw {
        let trimmed = entry.trim();
        if trimmed != KERNEL_GROUP_NAME && !is_valid_group_name(trimmed) {
            return Err(KernelError::InvalidArgument(format!(
                "invalid capability group name '{entry}' in 'groups'"
            )));
        }
        if !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_owned());
        }
    }
    Ok(out)
}

fn parse_skill_name_list(val: &Value) -> Result<Vec<String>> {
    let raw: Vec<String> = serde_json::from_value(val.clone()).map_err(|e| {
        KernelError::InvalidArgument(format!("invalid 'skills': expected string array ({e})"))
    })?;
    let mut out = Vec::with_capacity(raw.len());
    for entry in raw {
        let trimmed = entry.trim();
        if !is_valid_skill_name(trimmed) {
            return Err(KernelError::InvalidArgument(format!(
                "invalid skill name '{entry}' in 'skills'"
            )));
        }
        if !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_owned());
        }
    }
    Ok(out)
}

fn parse_optional_string(args: &Value, field: &str) -> Result<Option<String>> {
    match args.get(field) {
        None => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(KernelError::InvalidArgument(format!(
            "invalid '{field}': expected non-empty string"
        ))),
    }
}

fn parse_string_field_patch(args: &Value, field: &str) -> Result<FieldPatch<String>> {
    match args.get(field) {
        None => Ok(FieldPatch::Unchanged),
        Some(Value::Null) => Ok(FieldPatch::Clear),
        Some(Value::String(s)) => Ok(FieldPatch::Set(s.clone())),
        Some(_) => Err(KernelError::InvalidArgument(format!(
            "invalid '{field}': expected string or null"
        ))),
    }
}

fn parse_optional_labels_map(args: &Value) -> Result<BTreeMap<String, String>> {
    match args.get("labels") {
        None | Some(Value::Null) => Ok(BTreeMap::new()),
        Some(val) => serde_json::from_value::<BTreeMap<String, String>>(val.clone()).map_err(|e| {
            KernelError::InvalidArgument(format!(
                "invalid 'labels': expected string-to-string object ({e})"
            ))
        }),
    }
}

fn parse_optional_label_patch_map(args: &Value) -> Result<BTreeMap<String, Option<String>>> {
    match args.get("labels") {
        None | Some(Value::Null) => Ok(BTreeMap::new()),
        Some(val) => serde_json::from_value::<BTreeMap<String, Option<String>>>(val.clone())
            .map_err(|e| {
                KernelError::InvalidArgument(format!(
                    "invalid 'labels': expected object mapping string keys to string or null ({e})"
                ))
            }),
    }
}

fn required_str<'a>(args: &'a Value, field: &str) -> Result<&'a str> {
    args.get(field)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| KernelError::InvalidArgument(format!("missing non-empty string '{field}'")))
}
