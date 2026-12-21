// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Symmetrical peer pairing subcommands: `om pair { join | create | list | revoke }`.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::{Args, Subcommand, ValueEnum};
use host::extension::load_extension_manifest_from_file;
use host::theme::{success_badge, warning_badge};
use proto::hook::HookPoint;
use proto::{ExtensionId, ExtensionPermissions, SourceId, SyscallScope, UpcallKind};
use sdk::{CreatePairingRequest, OMachineClient, PairOptions};
use serde_json::json;

use crate::cli::ui::{
    print_created_pairing_ticket, print_json, print_paired_card, print_pairing_tickets_table,
};
use crate::env::{default_device_label, detect_color_mode, resolve_iroh_relay};
use crate::error::{CliError, Result};
use crate::store::MachineProfile;
use crate::target::{ConnectionTarget, TargetOptions};

/// Subcommands under `om pair`.
#[derive(Debug, Subcommand)]
pub enum PairCommand {
    /// Redeem a single-use `om://p/...` pairing URI, verify `MachineId`, and store its `0600` bearer token.
    Join(PairJoinArgs),
    /// Mint a new single-use peer pairing ticket & adaptive 1:1 QR code on the connected server.
    Create(Box<PairCreateArgs>),
    /// List active unredeemed pairing tickets on the connected server.
    List,
    /// Revoke an unredeemed pairing ticket by `ticket_id`.
    Revoke(PairRevokeArgs),
}

/// CLI arguments for `om pair join`.
#[derive(Debug, Args)]
pub struct PairJoinArgs {
    /// Compact `om://p/<base64url>` pairing URI displayed by `oms` or `om pair create`.
    pub uri: String,
    /// Optional local alias for this server in `machines.toml` (defaults to handle/name or `"default"`).
    #[arg(long)]
    pub name: Option<String>,
    /// Human-readable label for this workstation stored on the server (defaults to local hostname).
    #[arg(long)]
    pub label: Option<String>,
    /// Optional explicit `SourceId` requested when joining an open peer ticket (e.g. `"cli:work"`).
    #[arg(long)]
    pub source: Option<String>,
}

/// Plane permission preset for `om pair create` and `om token create`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PlanePreset {
    /// Full three-plane peer access (Data + Control + Extension; default for personal devices).
    #[default]
    Full,
    /// Conversational Data Plane only (ideal for restricted IM bridges or chat-only surfaces).
    Data,
    /// Administrative Control Plane only (scripts, monitoring dashboards).
    Control,
    /// Scoped Extension + Control Plane bound to explicit `ExtensionPermissions` (sidecars, remote nodes, robots).
    Extension,
}

/// CLI `ValueEnum` matching canonical `extension.toml` `[permissions].upcalls` entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum UpcallArg {
    /// Register `CapabilityGroup` tools.
    #[value(name = "capability")]
    Capability,
    /// Mount ephemeral session-scoped remote skills.
    #[value(name = "skill")]
    Skill,
    /// Register synchronous boundary hooks on declared `--hook-point`s.
    #[value(name = "hook")]
    Hook,
    /// Subscribe to asynchronous `SignalBus` streams.
    #[value(name = "signal")]
    Signal,
    /// Register declared `--control-provide` namespaces.
    #[value(name = "control")]
    Control,
}

impl From<UpcallArg> for UpcallKind {
    fn from(arg: UpcallArg) -> Self {
        match arg {
            UpcallArg::Capability => Self::Capability,
            UpcallArg::Skill => Self::Skill,
            UpcallArg::Hook => Self::Hook,
            UpcallArg::Signal => Self::Signal,
            UpcallArg::Control => Self::Control,
        }
    }
}

/// CLI `ValueEnum` matching canonical `extension.toml` `[permissions].syscalls` entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SyscallArg {
    /// Scoped `state.*` KV and `BlobStore` access.
    #[value(name = "storage")]
    Storage,
    /// Write-only `timeline.submit` and owned `timeline.cancel`.
    #[value(name = "timeline_submit")]
    TimelineSubmit,
    /// Read-only `event.list`, `bot.{roster,get,query}`, and `Events`/`Stream` signal subscriptions.
    #[value(name = "timeline_read")]
    TimelineRead,
    /// Passive immutable tape append (`event.append`) onto owned channels and attributed Foreground facts.
    #[value(name = "timeline_append")]
    TimelineAppend,
    /// Global specialist `Bot` lifecycle & messaging (`bot.*`).
    #[value(name = "bot_control")]
    BotControl,
    /// Scoped `slot.*` prompt slot updates.
    #[value(name = "prompt")]
    Prompt,
    /// Controlled `inference.generate` calls via kernel `Oracle`.
    #[value(name = "inference")]
    Inference,
    /// Scoped `secret.*` host encrypted vault access.
    #[value(name = "secrets")]
    Secrets,
    /// Domain-separated `identity.sign` signing under the machine's active Ed25519 key.
    #[value(name = "identity_sign")]
    IdentitySign,
    /// Cloud-authoritative skill catalog mutations (`skill.{put,delete}`).
    #[value(name = "skills")]
    Skills,
    /// Bot-scoped capability proxy invocation (`capability.bot_list`, `capability.bot_invoke`, `bot.talk` bridge).
    #[value(name = "capability_invoke")]
    CapabilityInvoke,
}

impl From<SyscallArg> for SyscallScope {
    fn from(arg: SyscallArg) -> Self {
        match arg {
            SyscallArg::Storage => Self::Storage,
            SyscallArg::TimelineSubmit => Self::TimelineSubmit,
            SyscallArg::TimelineRead => Self::TimelineRead,
            SyscallArg::TimelineAppend => Self::TimelineAppend,
            SyscallArg::BotControl => Self::BotControl,
            SyscallArg::Prompt => Self::Prompt,
            SyscallArg::Inference => Self::Inference,
            SyscallArg::Secrets => Self::Secrets,
            SyscallArg::IdentitySign => Self::IdentitySign,
            SyscallArg::Skills => Self::Skills,
            SyscallArg::CapabilityInvoke => Self::CapabilityInvoke,
        }
    }
}

/// CLI `ValueEnum` matching canonical `extension.toml` `[permissions].hook_points` entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum HookPointArg {
    /// Filter or normalize external input prior to tape ingestion.
    #[value(name = "before_input")]
    BeforeInput,
    /// Additive `Zone 3A` dynamic context enrichment prior to LLM inference.
    #[value(name = "before_infer")]
    BeforeInfer,
    /// Intercept or approve capability invocations prior to side effects.
    #[value(name = "before_capability")]
    BeforeCapability,
    /// Sanitize or redact capability results prior to tape persistence.
    #[value(name = "after_capability")]
    AfterCapability,
}

impl From<HookPointArg> for HookPoint {
    fn from(arg: HookPointArg) -> Self {
        match arg {
            HookPointArg::BeforeInput => Self::BeforeInput,
            HookPointArg::BeforeInfer => Self::BeforeInfer,
            HookPointArg::BeforeCapability => Self::BeforeCapability,
            HookPointArg::AfterCapability => Self::AfterCapability,
        }
    }
}

/// Shared declarative extension-permission flags flattened into both `om token create` and `om pair create`.
#[derive(Debug, Default, Args)]
pub struct ExtensionPermissionArgs {
    /// Load canonical `[permissions]` directly from an `extension.toml` manifest
    /// (may be paired with `--extension-id` to override the default mounted instance ID; mutually
    /// exclusive with inline permission flags).
    #[arg(
        long,
        conflicts_with_all = [
            "upcalls",
            "syscalls",
            "hook_points",
            "control_provide",
            "control_call",
            "control_call_interfaces",
            "signal_emit",
            "inference_models",
        ]
    )]
    pub extension_manifest: Option<PathBuf>,
    /// Canonical kebab-case extension ID bound to `ext:<id>` (e.g. `"robot"`, `"workspace-gpu"`).
    #[arg(long)]
    pub extension_id: Option<String>,
    /// Granted Extension Plane Upcall slot (`capability`, `skill`, `hook`, `signal`, `control`; repeatable).
    #[arg(long = "upcall", value_enum)]
    pub upcalls: Vec<UpcallArg>,
    /// Granted host Syscall scope (`storage`, `timeline_submit`, `timeline_read`, `timeline_append`, `bot_control`, `prompt`, `inference`, `secrets`, `identity_sign`, `skills`, `capability_invoke`; repeatable).
    #[arg(long = "syscall", value_enum)]
    pub syscalls: Vec<SyscallArg>,
    /// Allowed synchronous Hook point (`before_input`, `before_infer`, `before_capability`, `after_capability`; repeatable).
    #[arg(long = "hook-point", value_enum)]
    pub hook_points: Vec<HookPointArg>,
    /// Allowed non-reserved Control Plane namespace provided by this extension (repeatable).
    #[arg(long = "control-provide")]
    pub control_provide: Vec<String>,
    /// Allowed external Control Plane RPC pattern (`*`, `<ns>.*`, or `<ns>.<action>`; repeatable).
    #[arg(long = "control-call")]
    pub control_call: Vec<String>,
    /// Allowed interface-scoped Control Plane RPC pattern (`<iface>@<major>.*` or `<iface>@<major>.<action>`; repeatable).
    #[arg(long = "control-call-interface")]
    pub control_call_interfaces: Vec<String>,
    /// Allowed non-reserved custom Signal Bus namespace emitted via `signal.emit` (repeatable).
    #[arg(long = "signal-emit")]
    pub signal_emit: Vec<String>,
    /// Optional `inference.generate` model allowlist entry (repeatable; empty = any configured model).
    #[arg(long = "inference-model")]
    pub inference_models: Vec<String>,
}

impl ExtensionPermissionArgs {
    /// Returns `true` when any extension manifest/ID/permission flag was supplied.
    #[must_use]
    pub fn has_any_flag(&self) -> bool {
        self.extension_manifest.is_some()
            || self.extension_id.is_some()
            || !self.upcalls.is_empty()
            || !self.syscalls.is_empty()
            || !self.hook_points.is_empty()
            || !self.control_provide.is_empty()
            || !self.control_call.is_empty()
            || !self.control_call_interfaces.is_empty()
            || !self.signal_emit.is_empty()
            || !self.inference_models.is_empty()
    }

    /// Resolves effective [`PlanePreset`] and optional validated [`ExtensionPermissions`].
    pub fn resolve_preset_and_permissions(
        &self,
        explicit_planes: Option<PlanePreset>,
        explicit_source: Option<&SourceId>,
    ) -> Result<(PlanePreset, Option<ExtensionPermissions>)> {
        let preset = match (explicit_planes, self.has_any_flag()) {
            (Some(PlanePreset::Extension), _) | (None, true) => PlanePreset::Extension,
            (Some(other), true) => {
                return Err(CliError::InvalidArgument(format!(
                    "extension permission flags cannot be combined with '--planes {}' (use '--planes extension' or omit '--planes')",
                    match other {
                        PlanePreset::Full => "full",
                        PlanePreset::Data => "data",
                        PlanePreset::Control => "control",
                        PlanePreset::Extension => "extension",
                    }
                )));
            }
            (Some(other), false) => other,
            (None, false) => PlanePreset::Full,
        };

        if preset != PlanePreset::Extension {
            return Ok((preset, None));
        }

        let perms = if let Some(path) = &self.extension_manifest {
            let manifest = load_extension_manifest_from_file(path)?;
            let ext_id = match &self.extension_id {
                Some(raw_id) => ExtensionId::new(raw_id.trim())?,
                None => manifest
                    .default_extension_id()
                    .map_err(CliError::InvalidArgument)?,
            };
            manifest
                .bind_permissions(&ext_id)
                .map_err(CliError::InvalidArgument)?
        } else if let Some(raw_id) = &self.extension_id {
            let ext_id = ExtensionId::new(raw_id.trim())?;
            let mut perms = ExtensionPermissions::minimal(ext_id);
            perms
                .upcalls
                .extend(self.upcalls.iter().copied().map(UpcallKind::from));
            perms
                .syscalls
                .extend(self.syscalls.iter().copied().map(SyscallScope::from));
            perms
                .hook_points
                .extend(self.hook_points.iter().copied().map(HookPoint::from));
            perms.control_provide.extend(
                self.control_provide
                    .iter()
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty()),
            );
            perms.control_call.extend(
                self.control_call
                    .iter()
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty()),
            );
            perms.control_call_interfaces.extend(
                self.control_call_interfaces
                    .iter()
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty()),
            );
            perms.signal_emit.extend(
                self.signal_emit
                    .iter()
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty()),
            );
            perms.inference_models.extend(
                self.inference_models
                    .iter()
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty()),
            );
            perms
        } else {
            return Err(CliError::InvalidArgument(
                "'--planes extension' requires either '--extension-manifest <extension.toml>' or '--extension-id <id>' (plus optional '--upcall'/'--syscall'/... flags)".to_owned(),
            ));
        };

        perms.validate().map_err(CliError::InvalidArgument)?;
        if let Some(src) = explicit_source {
            let expected = perms.extension_id.source_id();
            if src != &expected {
                return Err(CliError::InvalidArgument(format!(
                    "'--source {src}' does not match canonical extension source '{expected}' (omit '--source' or pass '{expected}')"
                )));
            }
        }
        Ok((PlanePreset::Extension, Some(perms)))
    }
}

/// CLI arguments for `om pair create`.
#[derive(Debug, Args)]
pub struct PairCreateArgs {
    /// Optional pinned `SourceId` (`None` = open peer ticket; auto-pinned to `ext:<id>` in extension mode).
    #[arg(long)]
    pub source: Option<String>,
    /// Plane permission preset (`full`, `data`, `control`, or `extension`; defaults to `full`, or `extension` when extension flags are supplied).
    #[arg(long, value_enum)]
    pub planes: Option<PlanePreset>,
    /// Ticket time-to-live in seconds (`10..=86400`; server default `300`).
    #[arg(long)]
    pub ttl_secs: Option<u64>,
    /// Optional fallback human-readable label recorded on the ticket.
    #[arg(long)]
    pub label: Option<String>,
    /// Optional explicit advertised endpoint override(s) embedded in the QR ticket (repeatable).
    #[arg(long = "advertise-endpoint")]
    pub advertised_endpoints: Vec<String>,
    /// Scoped extension permissions when pairing a remote extension, sidecar, or hardware node.
    #[command(flatten)]
    pub extension: ExtensionPermissionArgs,
}

/// CLI arguments for `om pair revoke`.
#[derive(Debug, Args)]
pub struct PairRevokeArgs {
    /// Identifier of the pairing ticket to revoke.
    pub ticket_id: String,
}

/// Executes a `pair` subcommand.
pub async fn run_pair(target_opts: &TargetOptions, cmd: PairCommand, json_out: bool) -> Result<()> {
    match cmd {
        PairCommand::Join(args) => run_join(target_opts, &args, json_out).await,
        PairCommand::Create(args) => run_create(target_opts, &args, json_out).await,
        PairCommand::List => run_list(target_opts, json_out).await,
        PairCommand::Revoke(args) => run_revoke(target_opts, &args, json_out).await,
    }
}

/// Redeems `uri`, verifies `MachineId`, and saves the paired machine profile + `0600` token.
pub async fn execute_pair_join(
    target_opts: &TargetOptions,
    uri: &str,
    name: Option<&str>,
    label: Option<String>,
    requested_source: Option<&str>,
) -> Result<(String, MachineProfile)> {
    let store = ConnectionTarget::store_for(target_opts);
    let saved_label = store.load_config().ok().and_then(|c| c.device_label);
    let resolved_label = label
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or(saved_label)
        .unwrap_or_else(default_device_label);
    let source_id = requested_source
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(SourceId::new)
        .transpose()?;

    let (iroh_relay_mode, iroh_relay_urls) = resolve_iroh_relay()?;
    let paired = OMachineClient::pair_from_uri(
        uri.trim(),
        PairOptions {
            device_label: Some(resolved_label),
            device_kind: Some("cli".to_owned()),
            source_id,
            allow_insecure_http: target_opts.allow_insecure_http,
            iroh_relay_mode,
            iroh_relay_urls,
        },
    )
    .await?;
    store.save_paired_machine(
        &paired,
        name,
        target_opts.allow_insecure_http,
        now_unix_ms(),
    )
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

async fn run_join(target_opts: &TargetOptions, args: &PairJoinArgs, json_out: bool) -> Result<()> {
    let (alias, profile) = execute_pair_join(
        target_opts,
        &args.uri,
        args.name.as_deref(),
        args.label.clone(),
        args.source.as_deref(),
    )
    .await?;
    if json_out {
        print_json(&json!({ "alias": alias, "profile": profile }))?;
    } else {
        print_paired_card(&alias, &profile);
    }
    Ok(())
}

async fn run_create(
    target_opts: &TargetOptions,
    args: &PairCreateArgs,
    json_out: bool,
) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    let source_id = args
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(SourceId::new)
        .transpose()?;
    let (preset, ext_perms) = args
        .extension
        .resolve_preset_and_permissions(args.planes, source_id.as_ref())?;
    let mut req = match preset {
        PlanePreset::Full => CreatePairingRequest::full(source_id),
        PlanePreset::Data => CreatePairingRequest::data_only(source_id),
        PlanePreset::Control => CreatePairingRequest::control_only(source_id),
        PlanePreset::Extension => CreatePairingRequest::extension(ext_perms.ok_or_else(|| {
            CliError::InvalidArgument("missing extension permissions".to_owned())
        })?),
    };
    req.ttl_secs = args.ttl_secs;
    req.label.clone_from(&args.label);
    if !args.advertised_endpoints.is_empty() {
        req.endpoints = Some(args.advertised_endpoints.clone());
    }

    let created = target.client.pairing().create(&req).await?;
    if json_out {
        print_json(&created)?;
    } else {
        print_created_pairing_ticket(&created);
    }
    Ok(())
}

async fn run_list(target_opts: &TargetOptions, json_out: bool) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    let tickets = target.client.pairing().list().await?;
    if json_out {
        print_json(&json!({ "tickets": tickets }))?;
    } else {
        print_pairing_tickets_table(&tickets);
    }
    Ok(())
}

async fn run_revoke(
    target_opts: &TargetOptions,
    args: &PairRevokeArgs,
    json_out: bool,
) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    let revoked = target.client.pairing().revoke(&args.ticket_id).await?;
    if json_out {
        print_json(&json!({ "ticket_id": args.ticket_id, "revoked": revoked }))?;
    } else {
        let mode = detect_color_mode();
        if revoked {
            println!(
                "{}",
                success_badge(
                    &format!("Revoked pairing ticket '{}'.", args.ticket_id),
                    mode
                )
            );
        } else {
            println!(
                "{}",
                warning_badge(
                    &format!(
                        "Pairing ticket '{}' was not found or already redeemed.",
                        args.ticket_id
                    ),
                    mode
                )
            );
        }
    }
    Ok(())
}
