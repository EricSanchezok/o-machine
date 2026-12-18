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
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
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
use proto::{BlobId, BotId, CapabilityOutput, ReasoningEffort, SourceId, Value};
use serde_json::json;

use crate::bot::{BotPool, BotSender};
use crate::capability::{
    Caller, Capability, CapabilityRegistry, InvokeContext, MissingGroupPrerequisite,
    ReadBlobCapability, suggest_similar_names,
};
use crate::error::{KernelError, Result};
use crate::gateway::Gateway;
use crate::runtime::{Envelope, PriorityInbox, prepend_attribution};
use crate::skill::SkillRegistry;
use crate::store::{
    BlobStore, BotCursor, BotPatch, BotPolicy, BotPolicyPatch, BotQuery, BotStatus, EventStore,
    NewEvent, pin_event_blobs, validate_channel_reply_to,
};

/// Maximum UTF-8 bytes of `instructions` returned inline by `query_bots(bot_id=...)`.
const MAX_DETAIL_INSTRUCTIONS_BYTES: usize = 2048;

/// Maximum available candidate names listed inline in `[unknown_group]` / `[unknown_skill]` errors.
const MAX_AVAILABLE_HINT_ITEMS: usize = 16;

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
                Arc::downgrade(skills),
            )),
        ),
        (
            AgentExposure::Foreground,
            Arc::new(PatchBotCapability::new(
                Arc::downgrade(bots),
                Arc::downgrade(capabilities),
                Arc::downgrade(skills),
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
    skills: Weak<SkillRegistry>,
}

impl SpawnCapability {
    fn new(
        bots: Weak<BotPool>,
        capabilities: Weak<CapabilityRegistry>,
        skills: Weak<SkillRegistry>,
    ) -> Self {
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
                            "description": "Exact capability group names to grant. Include helpful supporting groups (such as task checklists, wakeups, or memory) alongside role-specific groups, or omit to allow all permitted groups."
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
            skills,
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
        let initial_parts = resolve_optional_message_parts(
            &args,
            ctx.blobs.as_ref(),
            "spawn without an initial message",
        )
        .await?;
        let labels = parse_optional_labels_map(&args)?;
        let mount_groups = parse_optional_mount_groups(&args)?;
        let mount_skills = parse_optional_mount_skills(&args)?;

        if let Some(groups) = mount_groups.as_deref()
            && let Some(err_output) = validate_requested_bot_groups(&self.capabilities, groups)?
        {
            return Ok(err_output);
        }
        if let Some(skills) = mount_skills.as_deref()
            && let Some(err_output) = validate_requested_skills(&self.skills, skills)?
        {
            return Ok(err_output);
        }

        let has_explicit_groups = mount_groups.is_some();
        let has_explicit_skills = mount_skills.is_some();
        let policy = build_spawn_policy(mount_groups, mount_skills);
        let effective_policy = policy.clone().unwrap_or_default();
        if has_explicit_groups
            && let Some(err_output) =
                check_mounted_group_prerequisites(&self.capabilities, &effective_policy, None)?
        {
            return Ok(err_output);
        }
        if has_explicit_skills
            && let Some(err_output) = check_mounted_skill_prerequisites(
                &self.capabilities,
                &self.skills,
                &effective_policy,
                None,
            )?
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
        Ok(CapabilityOutput::text(
            build_spawn_receipt(&record).to_string(),
        ))
    }
}

struct PatchBotCapability {
    spec: CapabilitySpec,
    bots: Weak<BotPool>,
    capabilities: Weak<CapabilityRegistry>,
    skills: Weak<SkillRegistry>,
}

impl PatchBotCapability {
    fn new(
        bots: Weak<BotPool>,
        capabilities: Weak<CapabilityRegistry>,
        skills: Weak<SkillRegistry>,
    ) -> Self {
        Self {
            spec: CapabilitySpec {
                name: KERNEL_CAPABILITY_PATCH_BOT.to_owned(),
                description: "Update an existing Bot's lasting configuration (prefer incremental `add_groups`/`remove_groups`, `add_skills`/`remove_skills`, or `append_instructions` over full replacement). Changes persist immediately; pass optional `text`/`blobs` to wake or continue the Bot right after patching.".to_owned(),
                params_schema: json!({
                    "type": "object",
                    "required": ["bot_id"],
                    "properties": {
                        "bot_id": { "type": "string", "description": "Target persistent Bot ID (`bot_...`)" },
                        "name": { "type": "string", "description": "Replacement short handle" },
                        "role": { "type": "string", "description": "Replacement ongoing responsibility." },
                        "instructions": {
                            "type": ["string", "null"],
                            "description": "Replacement standing guidance, or null to clear it (mutually exclusive with `append_instructions`)."
                        },
                        "append_instructions": {
                            "type": "string",
                            "minLength": 1,
                            "description": "Additional standing guidance appended to existing instructions without overwriting them (mutually exclusive with `instructions`)."
                        },
                        "groups": {
                            "type": ["array", "null"],
                            "items": { "type": "string" },
                            "description": "Full replacement capability group list, or null to allow all permitted groups (mutually exclusive with `add_groups`/`remove_groups`)."
                        },
                        "add_groups": {
                            "type": "array",
                            "minItems": 1,
                            "items": { "type": "string" },
                            "description": "Capability group names to add to this Bot's mounted groups without dropping existing ones (mutually exclusive with `groups`)."
                        },
                        "remove_groups": {
                            "type": "array",
                            "minItems": 1,
                            "items": { "type": "string" },
                            "description": "Capability group names to remove from this Bot's mounted groups (mutually exclusive with `groups`; cannot remove 'kernel')."
                        },
                        "skills": {
                            "type": ["array", "null"],
                            "items": { "type": "string" },
                            "description": "Full replacement skill list, or null to allow all permitted skills (mutually exclusive with `add_skills`/`remove_skills`)."
                        },
                        "add_skills": {
                            "type": "array",
                            "minItems": 1,
                            "items": { "type": "string" },
                            "description": "Skill names to add without dropping existing mounted skills (mutually exclusive with `skills`)."
                        },
                        "remove_skills": {
                            "type": "array",
                            "minItems": 1,
                            "items": { "type": "string" },
                            "description": "Skill names to remove from this Bot's mounted skills (mutually exclusive with `skills`)."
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
                        },
                        "text": message_text_schema("Optional follow-up message delivered to the Bot immediately after the configuration update commits (not sent if patching fails)."),
                        "blobs": message_blobs_schema("Optional existing blob IDs to attach to the follow-up message (metadata is resolved automatically).")
                    },
                    "additionalProperties": false
                }),
                exposure: None,
                locks: vec!["bot:{bot_id}".to_owned()],
                interrupt_policy: InterruptPolicy::Cancel,
                effect: CapabilityEffect::immediate(
                    vec!["bot:{bot_id}".to_owned()],
                    vec!["bot:{bot_id}".to_owned()],
                ),
                surface: InvocationSurface::Direct,
            },
            bots,
            capabilities,
            skills,
        }
    }
    fn validate_and_build_policy(
        &self,
        existing_policy: &BotPolicy,
        groups_mutation: &MountMutation,
        skills_mutation: &MountMutation,
    ) -> Result<std::result::Result<Option<BotPolicyPatch>, CapabilityOutput>> {
        if let Some(requested_groups) = groups_mutation.requested_additions()
            && let Some(err_output) =
                validate_requested_bot_groups(&self.capabilities, requested_groups)?
        {
            return Ok(Err(err_output));
        }
        if let Some(requested_skills) = skills_mutation.requested_additions()
            && let Some(err_output) = validate_requested_skills(&self.skills, requested_skills)?
        {
            return Ok(Err(err_output));
        }
        let (policy_patch, preview_policy) = build_mount_policy_patch_from_existing(
            existing_policy,
            groups_mutation,
            skills_mutation,
        );
        if let Some(preview) = preview_policy.as_ref() {
            if groups_mutation.restricts_or_mutates() {
                let has_explicit_allowlist = matches!(
                    preview
                        .layers
                        .get(MOUNT_POLICY_LAYER)
                        .and_then(|layer| layer.capabilities.as_ref()),
                    Some(PolicyRule::AllowOnly { .. })
                );
                let only_groups = if has_explicit_allowlist {
                    Some(None)
                } else {
                    groups_mutation.requested_additions().map(Some)
                };
                if let Some(scope) = only_groups
                    && let Some(err_output) =
                        check_mounted_group_prerequisites(&self.capabilities, preview, scope)?
                {
                    return Ok(Err(err_output));
                }
            }
            if let Some(err_output) = check_mounted_skill_prerequisites(
                &self.capabilities,
                &self.skills,
                preview,
                skills_mutation.requested_additions(),
            )? {
                return Ok(Err(err_output));
            }
        }
        Ok(Ok(policy_patch))
    }
}

#[async_trait]
impl Capability for PatchBotCapability {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, args: Value, ctx: InvokeContext) -> Result<CapabilityOutput> {
        let bots = upgrade_bots(&self.bots)?;
        let bot_id = resolve_bot_id_with_hint(&bots, required_str(&args, "bot_id")?, "bot_id")?;
        let parsed = parse_patch_bot_args(&args)?;
        let wakeup_parts = resolve_optional_message_parts(
            &args,
            ctx.blobs.as_ref(),
            "patch a Bot without waking it",
        )
        .await?;

        if parsed.updated_fields.is_empty() {
            let msg = if wakeup_parts.is_some() {
                format!(
                    "no configuration fields specified; use '{KERNEL_CAPABILITY_TALK}' to message a Bot without changing its configuration"
                )
            } else {
                "patch_bot requires at least one configuration field to update".to_owned()
            };
            return Err(KernelError::InvalidArgument(msg));
        }

        let Some(existing) = bots.get(&bot_id).await? else {
            return bot_not_found_with_hint(&bots, &bot_id);
        };
        if existing.status.is_closed() {
            return Err(KernelError::BotClosed(bot_id));
        }

        let policy_patch = match self.validate_and_build_policy(
            &existing.policy,
            &parsed.groups_mutation,
            &parsed.skills_mutation,
        )? {
            Ok(patch) => patch,
            Err(err_output) => return Ok(err_output),
        };
        let instructions = resolve_instructions_mutation(
            parsed.instructions_mutation,
            existing.instructions.as_deref(),
        );

        let was_running = existing.status == BotStatus::Running;
        let sender = BotSender::Agent(ctx.caller);
        let updated = bots
            .patch(
                &sender,
                &bot_id,
                BotPatch {
                    name: parsed.name,
                    role: parsed.role,
                    instructions,
                    policy: policy_patch,
                    model: parsed.model,
                    reasoning_effort: parsed.reasoning_effort,
                    labels: parsed.labels,
                },
            )
            .await?;

        let message_delivered = if let Some(parts) = wakeup_parts {
            let _ = bots
                .talk(&sender, &bot_id, parts, Priority::Normal, None)
                .await?;
            true
        } else {
            false
        };
        let effective_status = if message_delivered {
            bots.get(&bot_id)
                .await?
                .map_or(updated.status, |rec| rec.status)
        } else {
            updated.status
        };
        let applies_on = if message_delivered && !was_running {
            "this_run"
        } else {
            "next_run"
        };
        Ok(CapabilityOutput::text(
            build_patch_receipt(
                &updated,
                &parsed.updated_fields,
                effective_status,
                applies_on,
                message_delivered,
            )
            .to_string(),
        ))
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
                locks: vec!["bot:{bot_id}".to_owned()],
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
        let bots = upgrade_bots(&self.bots)?;
        let bot_id = resolve_bot_id_with_hint(&bots, required_str(&args, "bot_id")?, "bot_id")?;
        let stopped = match bots.stop(&bot_id).await {
            Ok(stopped) => stopped,
            Err(KernelError::BotNotFound(missing)) => {
                return bot_not_found_with_hint(&bots, &missing);
            }
            Err(err) => return Err(err),
        };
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
                locks: vec!["bot:{bot_id}".to_owned()],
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
        let bots = upgrade_bots(&self.bots)?;
        let bot_id = resolve_bot_id_with_hint(&bots, required_str(&args, "bot_id")?, "bot_id")?;
        let closed = match bots.close(&bot_id).await {
            Ok(closed) => closed,
            Err(KernelError::BotNotFound(missing)) => {
                return bot_not_found_with_hint(&bots, &missing);
            }
            Err(err) => return Err(err),
        };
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
                            "description": "Target Bot ID (`bot_...`) — or 'foreground' (Bots only) when replying back to Foreground."
                        },
                        "text": message_text_schema("Message text (UTF-8 / Markdown). Provide `text`, `blobs`, or both."),
                        "blobs": message_blobs_schema("Existing blob IDs to attach (images, PDFs, files). Metadata is resolved automatically. Provide `text`, `blobs`, or both."),
                        "priority": {
                            "type": "string",
                            "enum": ["low", "normal", "high", "urgent"],
                            "description": "Delivery priority (default 'normal'; 'high' lets waiting background-capable tools hand off early; 'urgent' preempts and interrupts the recipient's active step—use sparingly)"
                        }
                    },
                    "additionalProperties": false
                }),
                exposure: None,
                locks: vec!["bot:{to}".to_owned()],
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

        let bots = upgrade_bots(&self.bots)?;
        let bot_id = resolve_bot_id_with_hint(&bots, to, "to")?;
        let sender = BotSender::Agent(ctx.caller);
        if let Err(err) = bots.talk(&sender, &bot_id, parts, priority, None).await {
            return match err {
                KernelError::BotNotFound(missing) => bot_not_found_with_hint(&bots, &missing),
                other => Err(other),
            };
        }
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
                            "type": "string",
                            "minLength": 1,
                            "description": "Opaque pagination token copied verbatim from a previous `next_cursor`"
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
    let mut obj = serde_json::Map::new();
    obj.insert("id".to_owned(), json!(record.id));
    if let Some(owner) = record.owner {
        obj.insert("owner".to_owned(), json!(owner));
    }
    obj.insert("name".to_owned(), json!(record.name));
    obj.insert("role".to_owned(), json!(record.role));
    if let Some(instructions) = record
        .instructions
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if instructions.len() > MAX_DETAIL_INSTRUCTIONS_BYTES {
            let end = instructions.floor_char_boundary(MAX_DETAIL_INSTRUCTIONS_BYTES);
            obj.insert("instructions".to_owned(), json!(&instructions[..end]));
            obj.insert("instructions_truncated".to_owned(), json!(true));
        } else {
            obj.insert("instructions".to_owned(), json!(instructions));
        }
    }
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
    obj.insert(
        "mounted_groups".to_owned(),
        json!(record.policy.mounted_groups_summary()),
    );
    obj.insert(
        "mounted_skills".to_owned(),
        json!(record.policy.mounted_skills_summary()),
    );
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
    obj.insert("mounted_groups".to_owned(), json!(item.mounted_groups));
    obj.insert("mounted_skills".to_owned(), json!(item.mounted_skills));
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
            let id = resolve_bot_id_with_hint(&bots, raw_id, "bot_id")?;
            let Some(record) = bots.get(&id).await? else {
                return bot_not_found_with_hint(&bots, &id);
            };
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
            Some(Value::String(token)) => Some(decode_bot_cursor_token(token)?),
            Some(_) => {
                return Err(KernelError::InvalidArgument(
                    "invalid 'cursor': expected opaque pagination token string".to_owned(),
                ));
            }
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
            resp.insert(
                "next_cursor".to_owned(),
                json!(encode_bot_cursor_token(&next_cursor)),
            );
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

fn resolve_bot_id_with_hint(bots: &BotPool, raw: &str, field: &str) -> Result<BotId> {
    BotPool::parse_bot_id(raw).map_err(|err| {
        let trimmed = raw.trim();
        let matches = matching_roster_bot_hints(bots, trimmed);
        if matches.is_empty() {
            err
        } else {
            KernelError::InvalidArgument(format!(
                "invalid '{field}' '{trimmed}': pass the exact Bot ID (did you mean {}?)",
                matches.join(", ")
            ))
        }
    })
}

fn bot_not_found_with_hint(bots: &BotPool, missing: &BotId) -> Result<CapabilityOutput> {
    let matches = matching_roster_bot_hints(bots, missing.as_str());
    if matches.is_empty() {
        return Err(KernelError::BotNotFound(missing.clone()));
    }
    let msg = format!(
        "bot '{missing}' not found; pass the exact Bot ID (did you mean {}?)",
        matches.join(", ")
    );
    Ok(CapabilityOutput::error(vec![Part::text(
        format_capability_error("bot_not_found", &msg),
    )]))
}

fn matching_roster_bot_hints(bots: &BotPool, query: &str) -> Vec<String> {
    bots.roster_snapshot()
        .iter()
        .filter(|b| b.name.eq_ignore_ascii_case(query))
        .map(|b| format!("'{}' ({})", b.id, b.name))
        .collect()
}

fn encode_bot_cursor_token(cursor: &BotCursor) -> String {
    let raw = format!("{}:{}", cursor.updated_at, cursor.id);
    URL_SAFE_NO_PAD.encode(raw.as_bytes())
}

fn decode_bot_cursor_token(token: &str) -> Result<BotCursor> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return Err(KernelError::InvalidArgument(
            "invalid 'cursor': expected non-empty opaque pagination token from a previous 'next_cursor'"
                .to_owned(),
        ));
    }
    let bytes = URL_SAFE_NO_PAD.decode(trimmed).map_err(|_| {
        KernelError::InvalidArgument(
            "invalid 'cursor': malformed pagination token (copy 'next_cursor' verbatim)".to_owned(),
        )
    })?;
    let decoded = std::str::from_utf8(&bytes).map_err(|_| {
        KernelError::InvalidArgument(
            "invalid 'cursor': malformed pagination token (copy 'next_cursor' verbatim)".to_owned(),
        )
    })?;
    let Some((ts_str, id_str)) = decoded.split_once(':') else {
        return Err(KernelError::InvalidArgument(
            "invalid 'cursor': malformed pagination token (copy 'next_cursor' verbatim)".to_owned(),
        ));
    };
    let updated_at = ts_str.parse::<i64>().map_err(|_| {
        KernelError::InvalidArgument(
            "invalid 'cursor': malformed pagination token (copy 'next_cursor' verbatim)".to_owned(),
        )
    })?;
    let id = BotId::new(id_str).map_err(|_| {
        KernelError::InvalidArgument(
            "invalid 'cursor': malformed pagination token (copy 'next_cursor' verbatim)".to_owned(),
        )
    })?;
    Ok(BotCursor { updated_at, id })
}

fn build_spawn_policy(
    mount_groups: Option<Vec<String>>,
    mount_skills: Option<Vec<String>>,
) -> Option<BotPolicy> {
    if mount_groups.is_none() && mount_skills.is_none() {
        return None;
    }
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
}

fn build_spawn_receipt(record: &crate::store::BotRecord) -> Value {
    let mut receipt = serde_json::Map::new();
    receipt.insert("bot_id".to_owned(), json!(record.id));
    receipt.insert("name".to_owned(), json!(record.name));
    receipt.insert("role".to_owned(), json!(record.role));
    if let Some(ref model) = record.model {
        receipt.insert("model".to_owned(), json!(model));
    }
    if let Some(effort) = record.reasoning_effort {
        receipt.insert("reasoning_effort".to_owned(), json!(effort));
    }
    if !record.labels.is_empty() {
        receipt.insert("labels".to_owned(), json!(record.labels));
    }
    receipt.insert("status".to_owned(), json!(record.status));
    receipt.insert(
        "mounted_groups".to_owned(),
        json!(record.policy.mounted_groups_summary()),
    );
    receipt.insert(
        "mounted_skills".to_owned(),
        json!(record.policy.mounted_skills_summary()),
    );
    Value::Object(receipt)
}

fn build_patch_receipt(
    updated: &crate::store::BotRecord,
    updated_fields: &[&'static str],
    effective_status: BotStatus,
    applies_on: &str,
    message_delivered: bool,
) -> Value {
    let mut receipt = serde_json::Map::new();
    receipt.insert("bot_id".to_owned(), json!(updated.id));
    receipt.insert("updated_fields".to_owned(), json!(updated_fields));
    receipt.insert(
        "mounted_groups".to_owned(),
        json!(updated.policy.mounted_groups_summary()),
    );
    receipt.insert(
        "mounted_skills".to_owned(),
        json!(updated.policy.mounted_skills_summary()),
    );
    if let Some(ref model) = updated.model {
        receipt.insert("model".to_owned(), json!(model));
    }
    if let Some(effort) = updated.reasoning_effort {
        receipt.insert("reasoning_effort".to_owned(), json!(effort));
    }
    if !updated.labels.is_empty() {
        receipt.insert("labels".to_owned(), json!(updated.labels));
    }
    receipt.insert("status".to_owned(), json!(effective_status));
    receipt.insert("applies_on".to_owned(), json!(applies_on));
    if message_delivered {
        receipt.insert("message_delivered".to_owned(), json!(true));
    }
    Value::Object(receipt)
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
    omit_hint: &str,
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
                    "{msg}; omit both 'text' and 'blobs' to {omit_hint}"
                ))
            }
            other => other,
        })
}

enum InstructionsMutation {
    Keep,
    Replace(FieldPatch<String>),
    Append(String),
}

enum MountMutation {
    Keep,
    Clear,
    Replace(Vec<String>),
    Delta {
        add: Vec<String>,
        remove: Vec<String>,
    },
}

impl MountMutation {
    fn is_keep(&self) -> bool {
        matches!(self, Self::Keep)
    }

    fn restricts_or_mutates(&self) -> bool {
        matches!(self, Self::Replace(_) | Self::Delta { .. })
    }

    fn requested_additions(&self) -> Option<&[String]> {
        match self {
            Self::Replace(items) => Some(items),
            Self::Delta { add, .. } if !add.is_empty() => Some(add),
            Self::Keep | Self::Clear | Self::Delta { .. } => None,
        }
    }
}

struct ParsedPatchBotArgs {
    name: Option<String>,
    role: Option<String>,
    instructions_mutation: InstructionsMutation,
    model: FieldPatch<String>,
    reasoning_effort: FieldPatch<ReasoningEffort>,
    labels: BTreeMap<String, Option<String>>,
    groups_mutation: MountMutation,
    skills_mutation: MountMutation,
    updated_fields: Vec<&'static str>,
}

fn parse_patch_bot_args(args: &Value) -> Result<ParsedPatchBotArgs> {
    let name = parse_optional_string(args, "name")?;
    let role = parse_optional_string(args, "role")?;
    let instructions_mutation = parse_instructions_mutation(args)?;
    let model = parse_string_field_patch(args, "model")?;
    let reasoning_effort = match args.get("reasoning_effort") {
        None => FieldPatch::Unchanged,
        Some(Value::Null) => FieldPatch::Clear,
        Some(val) => FieldPatch::Set(
            serde_json::from_value::<ReasoningEffort>(val.clone()).map_err(|e| {
                KernelError::InvalidArgument(format!("invalid 'reasoning_effort': {e}"))
            })?,
        ),
    };
    let labels = parse_optional_label_patch_map(args)?;
    let groups_mutation = parse_mount_mutation(
        args,
        "groups",
        "add_groups",
        "remove_groups",
        parse_group_name_list,
        true,
    )?;
    let skills_mutation = parse_mount_mutation(
        args,
        "skills",
        "add_skills",
        "remove_skills",
        parse_skill_name_list,
        false,
    )?;

    let mut updated_fields = Vec::new();
    if name.is_some() {
        updated_fields.push("name");
    }
    if role.is_some() {
        updated_fields.push("role");
    }
    if !matches!(instructions_mutation, InstructionsMutation::Keep) {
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
    if !groups_mutation.is_keep() {
        updated_fields.push("groups");
    }
    if !skills_mutation.is_keep() {
        updated_fields.push("skills");
    }

    Ok(ParsedPatchBotArgs {
        name,
        role,
        instructions_mutation,
        model,
        reasoning_effort,
        labels,
        groups_mutation,
        skills_mutation,
        updated_fields,
    })
}

fn parse_instructions_mutation(args: &Value) -> Result<InstructionsMutation> {
    let has_replace = args.get("instructions").is_some();
    let has_append = args.get("append_instructions").is_some();
    if has_replace && has_append {
        return Err(KernelError::InvalidArgument(
            "pass either 'instructions' (full replacement) or 'append_instructions' (incremental), not both"
                .to_owned(),
        ));
    }
    if has_replace {
        return Ok(InstructionsMutation::Replace(parse_string_field_patch(
            args,
            "instructions",
        )?));
    }
    if let Some(raw) = args.get("append_instructions") {
        let trimmed = raw
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                KernelError::InvalidArgument(
                    "invalid 'append_instructions': expected non-empty string".to_owned(),
                )
            })?;
        return Ok(InstructionsMutation::Append(trimmed.to_owned()));
    }
    Ok(InstructionsMutation::Keep)
}

fn resolve_instructions_mutation(
    mutation: InstructionsMutation,
    existing: Option<&str>,
) -> FieldPatch<String> {
    match mutation {
        InstructionsMutation::Keep => FieldPatch::Unchanged,
        InstructionsMutation::Replace(patch) => patch,
        InstructionsMutation::Append(extra) => {
            let combined = match existing.map(str::trim).filter(|s| !s.is_empty()) {
                Some(cur) => format!("{cur}\n\n{extra}"),
                None => extra,
            };
            FieldPatch::Set(combined)
        }
    }
}

fn parse_mount_mutation(
    args: &Value,
    replace_key: &str,
    add_key: &str,
    remove_key: &str,
    parser: fn(&Value) -> Result<Vec<String>>,
    forbid_remove_kernel: bool,
) -> Result<MountMutation> {
    let has_replace = args.get(replace_key).is_some();
    let has_add = args.get(add_key).is_some();
    let has_remove = args.get(remove_key).is_some();
    if has_replace && (has_add || has_remove) {
        return Err(KernelError::InvalidArgument(format!(
            "pass either '{replace_key}' (full replacement) or '{add_key}'/'{remove_key}' (incremental), not both"
        )));
    }
    if let Some(val) = args.get(replace_key) {
        return match val {
            Value::Null => Ok(MountMutation::Clear),
            other => parser(other).map(MountMutation::Replace),
        };
    }
    if !has_add && !has_remove {
        return Ok(MountMutation::Keep);
    }

    let add = match args.get(add_key) {
        None => Vec::new(),
        Some(val) => {
            let parsed = parser(val)?;
            if parsed.is_empty() {
                return Err(KernelError::InvalidArgument(format!(
                    "invalid '{add_key}': expected at least one item"
                )));
            }
            parsed
        }
    };
    let remove = match args.get(remove_key) {
        None => Vec::new(),
        Some(val) => {
            let parsed = parser(val)?;
            if parsed.is_empty() {
                return Err(KernelError::InvalidArgument(format!(
                    "invalid '{remove_key}': expected at least one item"
                )));
            }
            if forbid_remove_kernel && parsed.iter().any(|g| g == KERNEL_GROUP_NAME) {
                return Err(KernelError::InvalidArgument(
                    "cannot remove reserved 'kernel' built-in group in 'remove_groups'".to_owned(),
                ));
            }
            parsed
        }
    };
    if let Some(dup) = add.iter().find(|item| remove.contains(item)) {
        return Err(KernelError::InvalidArgument(format!(
            "'{dup}' cannot appear in both '{add_key}' and '{remove_key}'"
        )));
    }
    Ok(MountMutation::Delta { add, remove })
}

fn validate_requested_bot_groups(
    capabilities: &Weak<CapabilityRegistry>,
    groups: &[String],
) -> Result<Option<CapabilityOutput>> {
    let registry = capabilities.upgrade().ok_or(KernelError::ShuttingDown)?;
    let online = registry.online_bot_group_names();
    let candidates: Vec<&str> = online.iter().map(String::as_str).collect();
    let mut fg_only = Vec::new();
    let mut unknown = Vec::new();
    for g in groups {
        if g == KERNEL_GROUP_NAME || online.binary_search(g).is_ok() {
            continue;
        }
        if registry.is_foreground_only_group(g) {
            fg_only.push(g.as_str());
        } else {
            unknown.push(g.as_str());
        }
    }
    if fg_only.is_empty() && unknown.is_empty() {
        return Ok(None);
    }

    let available_suffix = format_available_list("available Bot groups", &candidates);
    if !fg_only.is_empty() {
        let formatted: Vec<String> = fg_only
            .iter()
            .map(|name| format_name_with_suggestion(name, &candidates))
            .collect();
        let msg = format!(
            "Foreground-only capability group(s) cannot be mounted on a Bot: {}{available_suffix}",
            formatted.join(", ")
        );
        return Ok(Some(CapabilityOutput::error(vec![Part::text(
            format_capability_error("invalid_argument", &msg),
        )])));
    }
    let formatted: Vec<String> = unknown
        .iter()
        .map(|name| format_name_with_suggestion(name, &candidates))
        .collect();
    let msg = format!(
        "unknown or offline Bot capability group(s): {}{available_suffix}",
        formatted.join(", ")
    );
    Ok(Some(CapabilityOutput::error(vec![Part::text(
        format_capability_error("unknown_group", &msg),
    )])))
}

fn validate_requested_skills(
    skills: &Weak<SkillRegistry>,
    requested: &[String],
) -> Result<Option<CapabilityOutput>> {
    let registry = upgrade_skills(skills)?;
    let summaries = registry.list_summaries();
    let candidates: Vec<&str> = summaries.iter().map(|s| s.name.as_str()).collect();
    let unknown: Vec<&str> = requested
        .iter()
        .map(String::as_str)
        .filter(|name| registry.get(name).is_none())
        .collect();
    if unknown.is_empty() {
        return Ok(None);
    }
    let formatted: Vec<String> = unknown
        .iter()
        .map(|name| format_name_with_suggestion(name, &candidates))
        .collect();
    let available_suffix = format_available_list("available skills", &candidates);
    let msg = format!(
        "unknown skill(s): {}{available_suffix}",
        formatted.join(", ")
    );
    Ok(Some(CapabilityOutput::error(vec![Part::text(
        format_capability_error("unknown_skill", &msg),
    )])))
}

fn format_name_with_suggestion(name: &str, candidates: &[&str]) -> String {
    let suggestions = suggest_similar_names(name, candidates, 2);
    if suggestions.is_empty() {
        format!("'{name}'")
    } else {
        let joined = suggestions
            .iter()
            .map(|s| format!("'{s}'"))
            .collect::<Vec<_>>()
            .join(" or ");
        format!("'{name}' (did you mean {joined}?)")
    }
}

fn format_available_list(label: &str, candidates: &[&str]) -> String {
    if candidates.is_empty() {
        format!("; {label}: (none online)")
    } else if candidates.len() <= MAX_AVAILABLE_HINT_ITEMS {
        format!("; {label}: {}", candidates.join(", "))
    } else {
        format!(
            "; {label}: {}, ... (+{} more)",
            candidates[..MAX_AVAILABLE_HINT_ITEMS].join(", "),
            candidates.len() - MAX_AVAILABLE_HINT_ITEMS
        )
    }
}

fn check_mounted_group_prerequisites(
    capabilities: &Weak<CapabilityRegistry>,
    policy: &BotPolicy,
    only_groups: Option<&[String]>,
) -> Result<Option<CapabilityOutput>> {
    let registry = capabilities.upgrade().ok_or(KernelError::ShuttingDown)?;
    let missing = registry.missing_group_prerequisites_for_bot(policy, only_groups);
    Ok(format_prerequisite_error("group", missing))
}

fn check_mounted_skill_prerequisites(
    capabilities: &Weak<CapabilityRegistry>,
    skills: &Weak<SkillRegistry>,
    policy: &BotPolicy,
    explicit_requested_skills: Option<&[String]>,
) -> Result<Option<CapabilityOutput>> {
    let mut skill_names: Vec<&str> = Vec::new();
    if let Some(PolicyRule::AllowOnly { allow, .. }) = policy
        .layers
        .get(MOUNT_POLICY_LAYER)
        .and_then(|layer| layer.skills.as_ref())
    {
        for sel in allow {
            if let SkillSelector::Skill(name) = sel
                && !skill_names.contains(&name.as_str())
            {
                skill_names.push(name.as_str());
            }
        }
    }
    if let Some(requested) = explicit_requested_skills {
        for name in requested {
            if !skill_names.contains(&name.as_str()) {
                skill_names.push(name.as_str());
            }
        }
    }
    if skill_names.is_empty() {
        return Ok(None);
    }
    let skill_registry = upgrade_skills(skills)?;
    let cap_registry = capabilities.upgrade().ok_or(KernelError::ShuttingDown)?;
    let records: Vec<_> = skill_names
        .into_iter()
        .filter_map(|name| skill_registry.get(name))
        .filter(|rec| policy.allows_skill(&rec.name, rec.source.as_ref()))
        .collect();
    if records.is_empty() {
        return Ok(None);
    }
    let pairs: Vec<(&str, &[proto::InterfaceRequirement])> = records
        .iter()
        .map(|rec| (rec.name.as_str(), rec.requires.as_slice()))
        .collect();
    let missing = cap_registry.missing_skill_prerequisites_for_bot(policy, &pairs);
    Ok(format_prerequisite_error("skill", missing))
}

fn format_prerequisite_error(
    subject_kind: &str,
    missing: Vec<(String, Vec<MissingGroupPrerequisite>)>,
) -> Option<CapabilityOutput> {
    if missing.is_empty() {
        return None;
    }
    let mut details = Vec::with_capacity(missing.len());
    let mut has_online_fix = false;
    let mut has_offline_provider = false;
    for (subject, reqs) in missing {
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
        details.push(format!(
            "{subject_kind} '{subject}' requires {}",
            parts.join(", ")
        ));
    }
    let guidance = match (has_online_fix, has_offline_provider) {
        (true, false) => "include the required capability group(s) in 'groups' or 'add_groups'.",
        (false, true) => {
            "the required companion service is currently offline; omit the unavailable item or wait until the service reconnects."
        }
        (true, true) => {
            "include the available companion group(s) in 'groups' or 'add_groups', and wait for any offline companion service to reconnect before mounting items that require it."
        }
        (false, false) => "check the required companion capability groups.",
    };
    let msg = format!("{}; {guidance}", details.join("; "));
    Some(CapabilityOutput::error(vec![Part::text(
        format_capability_error("missing_prerequisite", &msg),
    )]))
}

fn build_mount_policy_patch_from_existing(
    existing_policy: &BotPolicy,
    groups_mutation: &MountMutation,
    skills_mutation: &MountMutation,
) -> (Option<BotPolicyPatch>, Option<BotPolicy>) {
    if groups_mutation.is_keep() && skills_mutation.is_keep() {
        return (None, None);
    }
    let mut layer = existing_policy
        .layers
        .get(MOUNT_POLICY_LAYER)
        .cloned()
        .unwrap_or_default();

    apply_group_mutation(&mut layer.capabilities, groups_mutation);
    apply_skill_mutation(&mut layer.skills, skills_mutation);

    let mut layers = BTreeMap::new();
    layers.insert(
        MOUNT_POLICY_LAYER.to_owned(),
        (!layer.is_empty()).then_some(layer),
    );
    let patch = BotPolicyPatch {
        layers,
        ..BotPolicyPatch::default()
    };
    let mut preview = existing_policy.clone();
    preview.apply_patch(&patch);
    (Some(patch), Some(preview))
}

fn apply_group_mutation(
    rule: &mut Option<PolicyRule<CapabilitySelector>>,
    mutation: &MountMutation,
) {
    match mutation {
        MountMutation::Keep => {}
        MountMutation::Clear => *rule = None,
        MountMutation::Replace(groups) => {
            *rule = Some(PolicyRule::allow_groups_with_kernel(groups.iter().cloned()));
        }
        MountMutation::Delta { add, remove } => match rule {
            None => {
                if !remove.is_empty() {
                    *rule = Some(PolicyRule::All {
                        deny: remove
                            .iter()
                            .cloned()
                            .map(CapabilitySelector::Group)
                            .collect(),
                    });
                }
            }
            Some(PolicyRule::All { deny }) => {
                for g in add {
                    deny.retain(|sel| !matches!(sel, CapabilitySelector::Group(name) if name == g));
                }
                for g in remove {
                    let sel = CapabilitySelector::Group(g.clone());
                    if !deny.contains(&sel) {
                        deny.push(sel);
                    }
                }
                if deny.is_empty() {
                    *rule = None;
                }
            }
            Some(PolicyRule::AllowOnly { allow, deny }) => {
                let kernel_sel = CapabilitySelector::Group(KERNEL_GROUP_NAME.to_owned());
                if !allow.contains(&kernel_sel) {
                    allow.insert(0, kernel_sel);
                }
                for g in remove {
                    allow
                        .retain(|sel| !matches!(sel, CapabilitySelector::Group(name) if name == g));
                }
                for g in add {
                    let sel = CapabilitySelector::Group(g.clone());
                    deny.retain(|d| d != &sel);
                    if !allow.contains(&sel) {
                        allow.push(sel);
                    }
                }
            }
        },
    }
}

fn apply_skill_mutation(rule: &mut Option<PolicyRule<SkillSelector>>, mutation: &MountMutation) {
    match mutation {
        MountMutation::Keep => {}
        MountMutation::Clear => *rule = None,
        MountMutation::Replace(skills) => {
            *rule = Some(PolicyRule::allow_skills(skills.iter().cloned()));
        }
        MountMutation::Delta { add, remove } => match rule {
            None => {
                if !remove.is_empty() {
                    *rule = Some(PolicyRule::All {
                        deny: remove.iter().cloned().map(SkillSelector::Skill).collect(),
                    });
                }
            }
            Some(PolicyRule::All { deny }) => {
                for s in add {
                    deny.retain(|sel| !matches!(sel, SkillSelector::Skill(name) if name == s));
                }
                for s in remove {
                    let sel = SkillSelector::Skill(s.clone());
                    if !deny.contains(&sel) {
                        deny.push(sel);
                    }
                }
                if deny.is_empty() {
                    *rule = None;
                }
            }
            Some(PolicyRule::AllowOnly { allow, deny }) => {
                for s in remove {
                    allow.retain(|sel| !matches!(sel, SkillSelector::Skill(name) if name == s));
                }
                for s in add {
                    let sel = SkillSelector::Skill(s.clone());
                    deny.retain(|d| d != &sel);
                    if !allow.contains(&sel) {
                        allow.push(sel);
                    }
                }
            }
        },
    }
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
