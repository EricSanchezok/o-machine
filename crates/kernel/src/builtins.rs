// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Kernel built-in orchestration, skill-read, and communication capabilities:
//! - `Foreground`-exclusive: `spawn`, `patch_bot`, `stop`, `close`, `send`
//! - `Bot`-exclusive: `read_skill` (read-only fallback symmetric with `read_blob`)
//! - `Both` (Foreground + Bots): `talk`, `query_bots`, `read_blob`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Weak};

use async_trait::async_trait;
use proto::capability::{
    AgentExposure, CapabilityEffect, CapabilitySpec, InterruptPolicy, InvocationSurface,
    KERNEL_CAPABILITY_CLOSE, KERNEL_CAPABILITY_PATCH_BOT, KERNEL_CAPABILITY_QUERY_BOTS,
    KERNEL_CAPABILITY_READ_BLOB, KERNEL_CAPABILITY_READ_SKILL, KERNEL_CAPABILITY_SEND,
    KERNEL_CAPABILITY_SPAWN, KERNEL_CAPABILITY_STOP, KERNEL_CAPABILITY_TALK, KERNEL_GROUP_NAME,
    format_capability_error, is_valid_group_name,
};
use proto::control::BotSpawnRequest;
use proto::event::{AssistantTurn, EventKind, Part, Priority, Source};
use proto::identity::FieldPatch;
use proto::policy::{
    BotPolicyLayer, CapabilitySelector, MOUNT_POLICY_LAYER, PolicyRule, SkillSelector,
};
use proto::skill::is_valid_skill_name;
use proto::time::format_utc_rfc3339;
use proto::{BlobId, CapabilityOutput, ReasoningEffort, SourceId, Value};
use serde_json::json;

use crate::bot::{BotPool, BotSender};
use crate::capability::{
    Caller, Capability, CapabilityRegistry, InvokeContext, MissingGroupPrerequisite,
    ReadBlobCapability,
};
use crate::error::{KernelError, Result};
use crate::gateway::Gateway;
use crate::runtime::{Envelope, PriorityInbox, prepend_attribution};
use crate::skill::SkillRegistry;
use crate::store::{
    BlobStore, BotCursor, BotPatch, BotPolicy, BotPolicyPatch, BotQuery, BotStatus, EventStore,
    NewEvent, pin_event_blobs, validate_channel_reply_to,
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
    capabilities: &Arc<CapabilityRegistry>,
    gateway: &Arc<Gateway>,
    max_inline_bytes: Arc<AtomicUsize>,
) -> Vec<(AgentExposure, Arc<dyn Capability>)> {
    vec![
        (
            AgentExposure::Foreground,
            Arc::new(SpawnCapability::new(
                Arc::downgrade(bots),
                Arc::downgrade(capabilities),
            )),
        ),
        (
            AgentExposure::Foreground,
            Arc::new(PatchBotCapability::new(
                Arc::downgrade(bots),
                Arc::downgrade(capabilities),
            )),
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
                Arc::downgrade(capabilities),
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
    capabilities: Weak<CapabilityRegistry>,
}

impl SpawnCapability {
    fn new(bots: Weak<BotPool>, capabilities: Weak<CapabilityRegistry>) -> Self {
        Self {
            spec: CapabilitySpec {
                name: KERNEL_CAPABILITY_SPAWN.to_owned(),
                description: "Create a reusable Bot for a distinct responsibility when no existing Bot fits. An optional first message starts work asynchronously.".to_owned(),
                params_schema: json!({
                    "type": "object",
                    "required": ["name", "role"],
                    "properties": {
                        "name": { "type": "string", "description": "Short handle (e.g. 'code-reviewer')" },
                        "role": { "type": "string", "description": "Briefly describe what this Bot handles over time." },
                        "instructions": { "type": "string", "description": "Standing domain knowledge, principles and constraints. Put one-time requests in the first message." },
                        "groups": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Exact capability group names to grant. Omit to allow all otherwise permitted groups."
                        },
                        "skills": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Exact skill names to grant. Omit to allow all otherwise permitted skills."
                        },
                        "model": {
                            "type": "string",
                            "description": "Model alias or provider/model ID. Omit to inherit the default Bot model."
                        },
                        "reasoning_effort": {
                            "type": "string",
                            "enum": ["off", "low", "medium", "high", "max"],
                            "description": "Optional reasoning effort level for models that support reasoning (omit to inherit the default)"
                        },
                        "labels": {
                            "type": "object",
                            "additionalProperties": { "type": "string" },
                            "description": "Optional key-value tags for organizing and filtering Bots (up to 32 entries; lowercase ASCII keys; keys starting with 'kernel:' are reserved)"
                        },
                        "text": message_text_schema("Optional first message text to send to the new Bot."),
                        "blobs": message_blobs_schema("Optional existing blob IDs to attach to the first message (metadata is resolved automatically).")
                    },
                    "additionalProperties": false
                }),
                exposure: None,
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
                effect: CapabilityEffect::immediate(Vec::new(), vec!["bot:*".to_owned()]),
                surface: InvocationSurface::Direct,
            },
            bots,
            capabilities,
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
        let initial_parts = resolve_optional_message_parts(&args, ctx.blobs.as_ref()).await?;
        let labels = parse_optional_labels_map(&args)?;
        let mount_groups = parse_optional_mount_groups(&args)?;
        let mount_skills = parse_optional_mount_skills(&args)?;
        let has_explicit_groups = mount_groups.is_some();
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
        if has_explicit_groups
            && let Some(bot_policy) = policy.as_ref()
            && let Some(err_output) =
                check_mounted_group_prerequisites(&self.capabilities, bot_policy)?
        {
            return Ok(err_output);
        }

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
        let (mounted_groups, mounted_skills) = summarize_mounted_policy(&record.policy);
        let mut receipt = serde_json::Map::new();
        receipt.insert("bot_id".to_owned(), json!(record.id));
        receipt.insert("name".to_owned(), json!(record.name));
        receipt.insert("role".to_owned(), json!(record.role));
        if let Some(model) = record.model {
            receipt.insert("model".to_owned(), json!(model));
        }
        if let Some(effort) = record.reasoning_effort {
            receipt.insert("reasoning_effort".to_owned(), json!(effort));
        }
        if !record.labels.is_empty() {
            receipt.insert("labels".to_owned(), json!(record.labels));
        }
        receipt.insert("status".to_owned(), json!(record.status));
        receipt.insert("mounted_groups".to_owned(), mounted_groups);
        receipt.insert("mounted_skills".to_owned(), mounted_skills);
        Ok(CapabilityOutput::text(Value::Object(receipt).to_string()))
    }
}

struct PatchBotCapability {
    spec: CapabilitySpec,
    bots: Weak<BotPool>,
    capabilities: Weak<CapabilityRegistry>,
}

impl PatchBotCapability {
    fn new(bots: Weak<BotPool>, capabilities: Weak<CapabilityRegistry>) -> Self {
        Self {
            spec: CapabilitySpec {
                name: KERNEL_CAPABILITY_PATCH_BOT.to_owned(),
                description: "Change a Bot's lasting configuration. Changes persist immediately and apply on its next run. Send one-time requests as messages.".to_owned(),
                params_schema: json!({
                    "type": "object",
                    "required": ["bot_id"],
                    "properties": {
                        "bot_id": { "type": "string", "description": "Target persistent Bot ID" },
                        "name": { "type": "string", "description": "Replacement short handle" },
                        "role": { "type": "string", "description": "Replacement ongoing responsibility." },
                        "instructions": {
                            "type": ["string", "null"],
                            "description": "Replacement standing guidance, or null to clear it."
                        },
                        "groups": {
                            "type": ["array", "null"],
                            "items": { "type": "string" },
                            "description": "Replacement group names, or null to clear this restriction."
                        },
                        "skills": {
                            "type": ["array", "null"],
                            "items": { "type": "string" },
                            "description": "Replacement skill names, or null to clear this restriction."
                        },
                        "model": {
                            "type": ["string", "null"],
                            "description": "Replacement model alias or provider/model ID, or null to use the default."
                        },
                        "reasoning_effort": {
                            "type": ["string", "null"],
                            "enum": ["off", "low", "medium", "high", "max", null],
                            "description": "Replacement reasoning effort override, or null to revert to the default"
                        },
                        "labels": {
                            "type": "object",
                            "additionalProperties": { "type": ["string", "null"] },
                            "description": "Partial label updates: string sets/updates a key, null deletes a key (lowercase ASCII keys; keys starting with 'kernel:' are reserved)"
                        }
                    },
                    "additionalProperties": false
                }),
                exposure: None,
                locks: vec!["bot:{bot_id}".to_owned()],
                interrupt_policy: InterruptPolicy::Cancel,
                effect: CapabilityEffect::deferrable(
                    vec!["bot:{bot_id}".to_owned()],
                    vec!["bot:{bot_id}".to_owned()],
                ),
                surface: InvocationSurface::Direct,
            },
            bots,
            capabilities,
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
        let mut updated_fields = Vec::new();
        if name.is_some() {
            updated_fields.push("name");
        }
        if role.is_some() {
            updated_fields.push("role");
        }
        if !instructions.is_unchanged() {
            updated_fields.push("instructions");
        }
        if !model.is_unchanged() {
            updated_fields.push("model");
        }
        if !reasoning_effort.is_unchanged() {
            updated_fields.push("reasoning_effort");
        }
        if !labels.is_empty() {
            updated_fields.push("labels");
        }
        if !matches!(groups_patch, MountFieldPatch::Keep) {
            updated_fields.push("groups");
        }
        if !matches!(skills_patch, MountFieldPatch::Keep) {
            updated_fields.push("skills");
        }
        let bots = upgrade_bots(&self.bots)?;
        let sets_explicit_groups = matches!(groups_patch, MountFieldPatch::Set(_));
        let (policy, preview_policy) =
            build_mount_policy_patch(&bots, &bot_id, groups_patch, skills_patch).await?;
        if sets_explicit_groups
            && let Some(preview) = preview_policy.as_ref()
            && let Some(err_output) =
                check_mounted_group_prerequisites(&self.capabilities, preview)?
        {
            return Ok(err_output);
        }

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
        let mut receipt = serde_json::Map::new();
        receipt.insert("bot_id".to_owned(), json!(updated.id));
        receipt.insert("updated_fields".to_owned(), json!(updated_fields));
        if let Some(model) = updated.model {
            receipt.insert("model".to_owned(), json!(model));
        }
        if let Some(effort) = updated.reasoning_effort {
            receipt.insert("reasoning_effort".to_owned(), json!(effort));
        }
        if !updated.labels.is_empty() {
            receipt.insert("labels".to_owned(), json!(updated.labels));
        }
        receipt.insert("status".to_owned(), json!(updated.status));
        receipt.insert("applies_on".to_owned(), json!("next_run"));
        Ok(CapabilityOutput::text(Value::Object(receipt).to_string()))
    }
}

struct StopCapability {
    spec: CapabilitySpec,
    bots: Weak<BotPool>,
}

impl StopCapability {
    fn new(bots: Weak<BotPool>) -> Self {
        Self {
            spec: CapabilitySpec {
                name: KERNEL_CAPABILITY_STOP.to_owned(),
                description: "Interrupt a Bot's active work. Keep its role and history available."
                    .to_owned(),
                params_schema: json!({
                    "type": "object",
                    "required": ["bot_id"],
                    "properties": {
                        "bot_id": { "type": "string", "description": "Target Bot ID to interrupt" }
                    },
                    "additionalProperties": false
                }),
                exposure: None,
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
                effect: CapabilityEffect::deferrable(Vec::new(), vec!["bot:{bot_id}".to_owned()]),
                surface: InvocationSurface::Direct,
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
        let receipt = if stopped {
            json!({ "bot_id": bot_id, "stopped": true })
        } else {
            json!({ "bot_id": bot_id, "stopped": false, "note": "bot was already idle" })
        };
        Ok(CapabilityOutput::text(receipt.to_string()))
    }
}

struct CloseCapability {
    spec: CapabilitySpec,
    bots: Weak<BotPool>,
}

impl CloseCapability {
    fn new(bots: Weak<BotPool>) -> Self {
        Self {
            spec: CapabilitySpec {
                name: KERNEL_CAPABILITY_CLOSE.to_owned(),
                description:
                    "Permanently retire a Bot and stop its work. It will leave the roster, stop receiving messages and lose its background processes, wakeups and browser tabs."
                        .to_owned(),
                params_schema: json!({
                    "type": "object",
                    "required": ["bot_id"],
                    "properties": {
                        "bot_id": { "type": "string", "description": "Target Bot ID to retire permanently" }
                    },
                    "additionalProperties": false
                }),
                exposure: None,
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
                effect: CapabilityEffect::deferrable(Vec::new(), vec!["bot:{bot_id}".to_owned()]),
                surface: InvocationSurface::Direct,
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
    fn new(events: Arc<dyn EventStore>, gateway: Weak<Gateway>) -> Self {
        Self {
            spec: CapabilitySpec {
                name: KERNEL_CAPABILITY_SEND.to_owned(),
                description:
                    "Send a message to an external user channel (persisted durably even when no client session is currently online). Omit 'reply_to' for ordinary messages; pass 'reply_to' only when explicitly replying to a specific #<id> message from the same target channel."
                        .to_owned(),
                params_schema: json!({
                    "type": "object",
                    "required": ["target"],
                    "properties": {
                        "target": {
                            "type": "string",
                            "description": "Destination channel ID from `active_sources` or an incoming `[source: <id> ...]` header (e.g. 'tg:chat1', 'cli:local')"
                        },
                        "text": message_text_schema("Message text (UTF-8 / Markdown). Provide `text`, `blobs`, or both."),
                        "blobs": message_blobs_schema("Existing blob IDs to attach (images, PDFs, files). Metadata is resolved automatically. Provide `text`, `blobs`, or both."),
                        "reply_to": {
                            "type": "integer",
                            "minimum": 1,
                            "description": "Optional `#<id>` of a specific message from the same `target` channel to explicitly reply to; omit for ordinary standalone messages"
                        }
                    },
                    "additionalProperties": false
                }),
                exposure: None,
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
                // Channels are append-only output streams; leaving Tier-1 writes empty avoids
                // false-positive write-write rebases between independent concurrent replies on
                // the same channel while still staging `send` in `B_u` and routing intervening
                // commits through strict Tier-2 semantic validation (`D_val`).
                effect: CapabilityEffect::deferrable(Vec::new(), Vec::new()),
                surface: InvocationSurface::Direct,
            },
            events,
            gateway,
        }
    }

    fn resolve_target(gateway: &Gateway, id_str: &str) -> Result<Source> {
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
        Ok(Source::new(sid, inferred_kind))
    }
}

#[async_trait]
impl Capability for SendCapability {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, args: Value, ctx: InvokeContext) -> Result<CapabilityOutput> {
        let gateway = upgrade_gateway(&self.gateway)?;
        let target_str = required_str(&args, "target")?;
        let target = Self::resolve_target(&gateway, target_str)?;

        let parts = resolve_message_parts(&args, ctx.blobs.as_ref()).await?;
        let raw_reply_to = match args.get("reply_to") {
            None | Some(Value::Null) => None,
            Some(v) => Some(v.as_u64().ok_or_else(|| {
                KernelError::InvalidArgument(
                    "invalid 'reply_to': expected positive integer event ID (>= 1)".to_owned(),
                )
            })?),
        };
        let reply_to =
            validate_channel_reply_to(self.events.as_ref(), &target.id, raw_reply_to).await?;

        let kind = EventKind::Assistant(AssistantTurn {
            parts,
            reasoning: Vec::new(),
            calls: Vec::new(),
        });
        pin_event_blobs(ctx.blobs.as_ref(), &kind).await?;

        let event = self
            .events
            .append(
                NewEvent::channel(target.id.clone(), Some(target.clone()), kind, None)
                    .with_reply_to(reply_to),
            )
            .await?
            .into_event();
        let online_sessions = gateway.push_channel_event(&event);

        let mut receipt = serde_json::Map::new();
        receipt.insert("status".to_owned(), json!("sent"));
        receipt.insert("event_id".to_owned(), json!(event.id));
        receipt.insert("target".to_owned(), json!(target.id));
        if let Some(ref_id) = event.reply_to {
            receipt.insert("reply_to".to_owned(), json!(ref_id));
        }
        receipt.insert("online_sessions".to_owned(), json!(online_sessions));
        Ok(CapabilityOutput::text(Value::Object(receipt).to_string()))
    }
}

struct TalkCapability {
    spec: CapabilitySpec,
    bots: Weak<BotPool>,
    foreground_inbox: Arc<PriorityInbox>,
}

impl TalkCapability {
    fn new(bots: Weak<BotPool>, foreground_inbox: Arc<PriorityInbox>) -> Self {
        Self {
            spec: CapabilitySpec {
                name: KERNEL_CAPABILITY_TALK.to_owned(),
                description:
                    "Send a message when the recipient needs to act or is waiting for a result. This can wake an idle recipient and returns without waiting for a reply."
                        .to_owned(),
                params_schema: json!({
                    "type": "object",
                    "required": ["to"],
                    "properties": {
                        "to": {
                            "type": "string",
                            "description": "Target Bot ID (`bot_...`), or 'foreground' when replying from a Bot to Foreground."
                        },
                        "text": message_text_schema("Message text (UTF-8 / Markdown). Provide `text`, `blobs`, or both."),
                        "blobs": message_blobs_schema("Existing blob IDs to attach (images, PDFs, files). Metadata is resolved automatically. Provide `text`, `blobs`, or both."),
                        "priority": {
                            "type": "string",
                            "enum": ["low", "normal", "high", "urgent"],
                            "description": "Delivery priority (default 'normal'; 'urgent' preempts and interrupts the recipient's active step—use sparingly)"
                        }
                    },
                    "additionalProperties": false
                }),
                exposure: None,
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
                effect: CapabilityEffect::deferrable(Vec::new(), vec!["bot:{to}".to_owned()]),
                surface: InvocationSurface::Direct,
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
        let parts = resolve_message_parts(&args, ctx.blobs.as_ref()).await?;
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
    fn new(bots: Weak<BotPool>) -> Self {
        Self {
            spec: CapabilitySpec {
                name: KERNEL_CAPABILITY_QUERY_BOTS.to_owned(),
                description:
                    "Look up a Bot's existing summary, access and skills by ID, or search for suitable Bots. This is read-only and does not wake anyone. Reports can be stale. Avoid polling."
                        .to_owned(),
                params_schema: json!({
                    "type": "object",
                    "properties": {
                        "bot_id": { "type": "string", "description": "Exact Bot ID to inspect directly (ignores filter/pagination fields when set)" },
                        "status": { "type": "string", "enum": ["idle", "running", "failed", "cancelled", "closed"], "description": "Optional lifecycle status filter" },
                        "in_roster": { "type": "boolean", "description": "Optional filter on live Foreground roster visibility" },
                        "keyword": { "type": "string", "description": "Optional case-insensitive substring matched against name, role, and status note" },
                        "labels": {
                            "type": "object",
                            "additionalProperties": { "type": "string" },
                            "description": "Optional exact-match label filter (all specified key-value pairs must match)"
                        },
                        "cursor": {
                            "type": "object",
                            "description": "Pagination cursor copied verbatim from a previous `next_cursor`",
                            "required": ["updated_at", "id"],
                            "properties": {
                                "updated_at": { "type": "integer", "description": "Cursor timestamp from prior `next_cursor`" },
                                "id": { "type": "string", "description": "Cursor Bot ID from prior `next_cursor`" }
                            },
                            "additionalProperties": false
                        },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 100, "description": "Maximum Bots to return per page (default 20, max 100)" }
                    },
                    "additionalProperties": false
                }),
                exposure: None,
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
                effect: CapabilityEffect::read_only(vec!["bot:{bot_id}".to_owned()]),
                surface: InvocationSurface::Direct,
            },
            bots,
        }
    }
}

fn project_bot_detail_json(record: crate::store::BotRecord) -> Value {
    let (mounted_groups, mounted_skills) = summarize_mounted_policy(&record.policy);
    let mut obj = serde_json::Map::new();
    obj.insert("id".to_owned(), json!(record.id));
    if let Some(owner) = record.owner {
        obj.insert("owner".to_owned(), json!(owner));
    }
    obj.insert("name".to_owned(), json!(record.name));
    obj.insert("role".to_owned(), json!(record.role));
    if let Some(model) = record.model {
        obj.insert("model".to_owned(), json!(model));
    }
    if let Some(effort) = record.reasoning_effort {
        obj.insert("reasoning_effort".to_owned(), json!(effort));
    }
    if !record.labels.is_empty() {
        obj.insert("labels".to_owned(), json!(record.labels));
    }
    obj.insert("status".to_owned(), json!(record.status));
    if let Some(note) = record.status_note {
        obj.insert("status_note".to_owned(), json!(note));
    }
    obj.insert("mounted_groups".to_owned(), mounted_groups);
    obj.insert("mounted_skills".to_owned(), mounted_skills);
    obj.insert(
        "updated_at_utc".to_owned(),
        json!(format_utc_rfc3339(record.updated_at)),
    );
    Value::Object(obj)
}

fn project_bot_summary_json(item: crate::store::BotSummary) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("id".to_owned(), json!(item.id));
    if let Some(owner) = item.owner {
        obj.insert("owner".to_owned(), json!(owner));
    }
    obj.insert("name".to_owned(), json!(item.name));
    obj.insert("role".to_owned(), json!(item.role));
    if let Some(model) = item.model {
        obj.insert("model".to_owned(), json!(model));
    }
    if let Some(effort) = item.reasoning_effort {
        obj.insert("reasoning_effort".to_owned(), json!(effort));
    }
    if !item.labels.is_empty() {
        obj.insert("labels".to_owned(), json!(item.labels));
    }
    obj.insert("status".to_owned(), json!(item.status));
    if let Some(note) = item.status_note {
        obj.insert("status_note".to_owned(), json!(note));
    }
    obj.insert(
        "updated_at_utc".to_owned(),
        json!(format_utc_rfc3339(item.updated_at)),
    );
    Value::Object(obj)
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
                project_bot_detail_json(record).to_string(),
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
        let items: Vec<Value> = page
            .items
            .into_iter()
            .map(project_bot_summary_json)
            .collect();
        let mut resp = serde_json::Map::new();
        resp.insert("items".to_owned(), Value::Array(items));
        if let Some(next_cursor) = page.next_cursor {
            resp.insert("next_cursor".to_owned(), json!(next_cursor));
        }
        Ok(CapabilityOutput::text(Value::Object(resp).to_string()))
    }
}

struct ReadSkillCapability {
    capabilities: Weak<CapabilityRegistry>,
    spec: CapabilitySpec,
    skills: Weak<SkillRegistry>,
    max_inline_bytes: Arc<AtomicUsize>,
}

impl ReadSkillCapability {
    fn new(
        capabilities: Weak<CapabilityRegistry>,
        skills: Weak<SkillRegistry>,
        max_inline_bytes: Arc<AtomicUsize>,
    ) -> Self {
        Self {
            capabilities,
            spec: CapabilitySpec {
                name: KERNEL_CAPABILITY_READ_SKILL.to_owned(),
                description: "Read a skill's SKILL.md and file list, or one of its UTF-8 files."
                    .to_owned(),
                params_schema: json!({
                    "type": "object",
                    "required": ["name"],
                    "properties": {
                        "name": { "type": "string", "description": "Exact skill name from `# Available Skills`" },
                        "path": { "type": "string", "description": "Optional POSIX relative file path inside the skill (defaults to 'SKILL.md')" }
                    },
                    "additionalProperties": false
                }),
                exposure: None,
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
                effect: CapabilityEffect::read_only(vec!["skill:{name}".to_owned()]),
                surface: InvocationSurface::Direct,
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
        ensure_bot_skill_allowed(&ctx, &skills, clean_name, &self.capabilities)?;

        let max_inline = self.max_inline_bytes.load(Ordering::Acquire).max(256);
        let requested_path = path.map(str::trim).filter(|p| !p.is_empty());
        let target_is_entry = requested_path.is_none() || requested_path == Some("SKILL.md");
        // Reserve exact overhead for the `[skill ...]` header, optional bounded `files:` manifest,
        // and worst-case truncation footer so output stays bounded without double-offloading.
        let files_budget = (max_inline / 4).min(2048);
        let files_line = if target_is_entry {
            skills
                .get(clean_name)
                .and_then(|rec| format_bounded_skill_files(&rec.files, files_budget))
        } else {
            None
        };
        let files_overhead = files_line.as_ref().map_or(0, |line| line.len() + 1);
        let header_and_footer_reserve = 360_usize.saturating_add(files_overhead);
        let read_budget = max_inline.saturating_sub(header_and_footer_reserve).max(1);
        let loaded = skills.read_file(clean_name, path, read_budget).await?;

        let mut out = format!(
            "[skill name={} path={} blob_id={} size_bytes={} truncated={}]",
            loaded.skill, loaded.path, loaded.blob_id, loaded.size_bytes, loaded.truncated
        );
        if loaded.path == "SKILL.md"
            && let Some(line) = files_line
        {
            out.push('\n');
            out.push_str(&line);
        }
        out.push_str("\n\n");
        out.push_str(&loaded.content);
        if loaded.truncated
            && ctx.bot_policy.as_ref().is_none_or(|policy| {
                policy.allows_capability(KERNEL_CAPABILITY_READ_BLOB, KERNEL_GROUP_NAME, None)
            })
        {
            let _ = write!(
                out,
                "\n[truncated at {} of {} bytes; call {KERNEL_CAPABILITY_READ_BLOB}(id=\"{}\", offset={}) to inspect the remainder]",
                loaded.content.len(),
                loaded.size_bytes,
                loaded.blob_id,
                loaded.content.len()
            );
        }
        Ok(CapabilityOutput::text(out))
    }
}

fn format_bounded_skill_files(
    files: &[proto::skill::SkillFile],
    max_bytes: usize,
) -> Option<String> {
    if files.is_empty() || max_bytes < 16 {
        return None;
    }
    let mut line = String::from("files: ");
    for (idx, file) in files.iter().enumerate() {
        let remaining_after = files.len().saturating_sub(idx + 1);
        let suffix_reserve = if remaining_after > 0 {
            format!(", ... (+{remaining_after} more)").len()
        } else {
            0
        };
        let sep = if idx == 0 { "" } else { ", " };
        let needed = line.len() + sep.len() + file.path.len() + suffix_reserve;
        if needed > max_bytes && idx > 0 {
            let omitted = files.len().saturating_sub(idx);
            let _ = write!(line, ", ... (+{omitted} more)");
            return Some(line);
        }
        line.push_str(sep);
        line.push_str(&file.path);
    }
    Some(line)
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
    capabilities: &Weak<CapabilityRegistry>,
) -> Result<()> {
    let Some(policy) = ctx.bot_policy.as_deref() else {
        return Ok(());
    };
    let record = skills.get(skill_name);
    if !policy.allows_skill(
        skill_name,
        record.as_ref().and_then(|skill| skill.source.as_ref()),
    ) {
        return Err(KernelError::Unauthorized(format!(
            "skill '{skill_name}' is not permitted by this bot's policy"
        )));
    }
    if let Some(skill) = record.as_ref()
        && !skill.requires.is_empty()
    {
        let missing = capabilities.upgrade().map_or_else(
            || skill.requires.clone(),
            |host| host.missing_requirements_for_bot(policy, &skill.requires),
        );
        if !missing.is_empty() {
            let missing_ops: Vec<&str> = missing
                .iter()
                .flat_map(|req| req.operations.iter().map(String::as_str))
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            return Err(KernelError::Unauthorized(format!(
                "skill '{skill_name}' requires tools not mounted on this bot ({}); this bot's policy does not include the needed capability group",
                missing_ops.join(", ")
            )));
        }
    }
    Ok(())
}

fn summarize_mounted_policy(policy: &BotPolicy) -> (Value, Value) {
    let groups = if policy.is_unrestricted_capabilities() {
        json!("all")
    } else if policy.layers.len() == 1
        && let Some(layer) = policy.layers.get(MOUNT_POLICY_LAYER)
        && let Some(PolicyRule::AllowOnly { allow, deny }) = &layer.capabilities
        && deny.is_empty()
        && allow
            .iter()
            .all(|sel| matches!(sel, CapabilitySelector::Group(_)))
    {
        let names: Vec<&str> = allow
            .iter()
            .filter_map(|sel| match sel {
                CapabilitySelector::Group(g) if g != KERNEL_GROUP_NAME => Some(g.as_str()),
                _ => None,
            })
            .collect();
        json!(names)
    } else {
        json!("custom_policy")
    };

    let skills = if policy.is_unrestricted_skills() {
        json!("all")
    } else if policy.layers.len() == 1
        && let Some(layer) = policy.layers.get(MOUNT_POLICY_LAYER)
        && let Some(PolicyRule::AllowOnly { allow, deny }) = &layer.skills
        && deny.is_empty()
        && allow
            .iter()
            .all(|sel| matches!(sel, SkillSelector::Skill(_)))
    {
        let names: Vec<&str> = allow
            .iter()
            .filter_map(|sel| match sel {
                SkillSelector::Skill(s) => Some(s.as_str()),
                SkillSelector::Source(_) => None,
            })
            .collect();
        json!(names)
    } else {
        json!("custom_policy")
    };

    (groups, skills)
}

fn message_text_schema(description: &str) -> Value {
    json!({
        "type": "string",
        "description": description
    })
}

fn message_blobs_schema(description: &str) -> Value {
    json!({
        "type": "array",
        "items": { "type": "string", "minLength": 1 },
        "description": description
    })
}

async fn resolve_message_parts(args: &Value, blobs: &dyn BlobStore) -> Result<Vec<Part>> {
    let mut parts = Vec::new();
    if let Some(raw_text) = args.get("text") {
        match raw_text {
            Value::String(s) if !s.trim().is_empty() => parts.push(Part::text(s.clone())),
            Value::Null | Value::String(_) => {}
            _ => {
                return Err(KernelError::InvalidArgument(
                    "invalid 'text': expected string".to_owned(),
                ));
            }
        }
    }
    if let Some(raw_blobs) = args.get("blobs") {
        match raw_blobs {
            Value::Null => {}
            Value::Array(items) => {
                for (idx, item) in items.iter().enumerate() {
                    let raw_id = item.as_str().ok_or_else(|| {
                        KernelError::InvalidArgument(format!(
                            "invalid 'blobs[{idx}]': expected non-empty blob ID string"
                        ))
                    })?;
                    let id = BlobId::new(raw_id.trim())?;
                    let meta = blobs.head(&id).await?;
                    parts.push(Part::blob(meta.id, meta.mime, meta.name));
                }
            }
            _ => {
                return Err(KernelError::InvalidArgument(
                    "invalid 'blobs': expected array of blob ID strings".to_owned(),
                ));
            }
        }
    }
    if parts.is_empty() {
        return Err(KernelError::InvalidArgument(
            "message must include non-empty 'text' or at least one blob ID in 'blobs'".to_owned(),
        ));
    }
    Ok(parts)
}

async fn resolve_optional_message_parts(
    args: &Value,
    blobs: &dyn BlobStore,
) -> Result<Option<Vec<Part>>> {
    let has_text = !matches!(args.get("text"), None | Some(Value::Null));
    let has_blobs = !matches!(args.get("blobs"), None | Some(Value::Null));
    if !has_text && !has_blobs {
        return Ok(None);
    }
    resolve_message_parts(args, blobs)
        .await
        .map(Some)
        .map_err(|err| match err {
            KernelError::InvalidArgument(msg) if msg.starts_with("message must include") => {
                KernelError::InvalidArgument(format!(
                    "{msg}; omit both 'text' and 'blobs' to spawn without an initial message"
                ))
            }
            other => other,
        })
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

fn check_mounted_group_prerequisites(
    capabilities: &Weak<CapabilityRegistry>,
    policy: &BotPolicy,
) -> Result<Option<CapabilityOutput>> {
    let registry = capabilities.upgrade().ok_or(KernelError::ShuttingDown)?;
    let missing = registry.missing_group_prerequisites_for_bot(policy);
    if missing.is_empty() {
        return Ok(None);
    }
    let mut details = Vec::with_capacity(missing.len());
    let mut has_online_fix = false;
    let mut has_offline_provider = false;
    for (group, reqs) in missing {
        let parts: Vec<String> = reqs
            .into_iter()
            .map(|item| match item {
                MissingGroupPrerequisite::OnlineAlternatives(alts) if alts.len() == 1 => {
                    has_online_fix = true;
                    format!("'{}'", alts[0])
                }
                MissingGroupPrerequisite::OnlineAlternatives(alts) => {
                    has_online_fix = true;
                    format!("one of ({})", alts.join(" | "))
                }
                MissingGroupPrerequisite::NoOnlineProvider(req) => {
                    has_offline_provider = true;
                    format!(
                        "interface '{}' ({}) (currently offline)",
                        req.interface,
                        req.operations.join(", ")
                    )
                }
            })
            .collect();
        details.push(format!("group '{group}' requires {}", parts.join(", ")));
    }
    let guidance = match (has_online_fix, has_offline_provider) {
        (true, false) => "include the required capability group(s) in 'groups'.",
        (false, true) => {
            "the required companion service is currently offline; omit the unavailable group or wait until the service reconnects."
        }
        (true, true) => {
            "include the available companion group(s) in 'groups', and wait for any offline companion service to reconnect before mounting groups that require it."
        }
        (false, false) => "check the required companion capability groups.",
    };
    let msg = format!("{}; {guidance}", details.join("; "));
    Ok(Some(CapabilityOutput::error(vec![Part::text(
        format_capability_error("missing_prerequisite", &msg),
    )])))
}

async fn build_mount_policy_patch(
    bots: &BotPool,
    bot_id: &proto::BotId,
    groups_patch: MountFieldPatch,
    skills_patch: MountFieldPatch,
) -> Result<(Option<BotPolicyPatch>, Option<BotPolicy>)> {
    if matches!(groups_patch, MountFieldPatch::Keep)
        && matches!(skills_patch, MountFieldPatch::Keep)
    {
        return Ok((None, None));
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
    let patch = BotPolicyPatch {
        layers,
        ..BotPolicyPatch::default()
    };
    let mut preview = existing.policy;
    preview.apply_patch(&patch);
    Ok((Some(patch), Some(preview)))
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
