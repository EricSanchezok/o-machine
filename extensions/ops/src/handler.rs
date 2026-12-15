// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! [`sdk::ExtensionHandler`] implementation exposing `ext_ops_control__om` and mounting
//! `omachine-ops` + `omachine-shared` as `ops@1.0`-conditioned remote skills.

use std::sync::Arc;

use async_trait::async_trait;
use proto::capability::{
    AgentExposure, CapabilityEffect, CapabilityGroup, CapabilitySpec, InterruptPolicy,
    format_capability_error,
};
use proto::event::{Part, Source};
use proto::wire::ExtensionRegistration;
use proto::{CapabilityOutput, ContractVersion, InterfaceContract, Value, current_platform_target};
use sdk::{
    ExtensionCallContext, ExtensionHandler, ExtensionHandlerError, ExtensionSender, OMachineClient,
};
use serde_json::json;
use tracing::{info, warn};

use crate::contract::{
    DEFAULT_TIMEOUT_SECS, MAX_ARGS, MAX_TIMEOUT_SECS, OPS_CONTROL_GROUP, OPS_INTERFACE_NAME,
    OPS_TOOL_OM, OmExecRequest, OpsError, Result,
};
use crate::runner::OmRunner;
use crate::skills::build_remote_skills;

const CONTROL_GROUP_CLAIM: &str = "Administer this O-Machine instance via the om CLI: manage LLM providers, model slots, failover routes, extensions, MCP servers, embodied bodies, cloud skills, static prompt slots, and diagnostics. Pair with skills omachine-ops and omachine-shared.";

const CONTROL_GROUP_INSTRUCTIONS: &str = "\
You have direct administration access to this O-Machine instance via {{tool:om}}.
- Pass `om` subcommand arguments directly in `args` without a leading \"om\" (for example `[\"status\", \"--json\"]` or `[\"model\", \"provider\", \"list\", \"--json\"]`).
- Target connection and authentication are already bound to this server; never pass `--machine`, `--endpoint`, `--token`, or `--cli-dir`.
- Prefer `--json` for structured reads, and inspect unfamiliar subcommands with `<cmd> --help` or `[\"control\", \"inspect\", \"<namespace>\", \"--json\"]` before guessing flags.
- Never place raw API keys or secrets inside `args`; pass them through `stdin` paired with `--api-key-stdin`, `--secret-stdin`, or `--value-stdin`.
- Load detailed operational playbooks on demand with {{builtin:read_skill}} on `omachine-ops` (and its `references/*.md`) and `omachine-shared`.
- Confirm with the user before destructive, trust-modifying, or disruptive actions (removing extensions, revoking tokens, adding trusted keys, deleting skills or slots).";

/// Extension runtime serving `ext_ops_control__om` and reconciling mounted operational skills.
pub struct OpsHandler {
    runner: Arc<OmRunner>,
    omachine: OMachineClient,
    sender: ExtensionSender,
}

impl OpsHandler {
    /// Creates a new [`OpsHandler`] bound to `runner`, `omachine`, and `sender`.
    #[must_use]
    pub fn new(runner: Arc<OmRunner>, omachine: OMachineClient, sender: ExtensionSender) -> Self {
        Self {
            runner,
            omachine,
            sender,
        }
    }

    /// Builds the static `control` [`CapabilityGroup`] exposing `om` (`ext_ops_control__om`).
    pub fn capability_group() -> Result<CapabilityGroup> {
        let interface = InterfaceContract::new(OPS_INTERFACE_NAME, ContractVersion::new(1, 0))
            .map_err(OpsError::InvalidArgument)?;

        let om_tool = CapabilitySpec {
            name: OPS_TOOL_OM.to_owned(),
            description: format!(
                "Run a non-interactive O-Machine CLI command against this server. Pass subcommand arguments in `args` without a leading 'om'. Interactive, infinite-streaming, client-only, and host-filesystem path commands/flags are blocked. Use `stdin` with `--api-key-stdin` or `--secret-stdin` for secrets; default timeout is {DEFAULT_TIMEOUT_SECS}s."
            ),
            params_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["args"],
                "properties": {
                    "args": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": MAX_ARGS,
                        "items": {
                            "type": "string",
                            "description": "Single CLI argument passed directly to `om` without shell parsing (no leading 'om')."
                        },
                        "description": "Argument vector for `om`, for example [\"status\", \"--json\"] or [\"ext\", \"install\", \"memory\", \"--json\"]."
                    },
                    "stdin": {
                        "type": "string",
                        "description": "Optional UTF-8 text piped to command stdin and closed immediately. Use this with `--api-key-stdin`, `--secret-stdin`, or `--value-stdin` instead of placing secrets in `args`."
                    },
                    "timeout_secs": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_TIMEOUT_SECS,
                        "description": format!("Optional command timeout in seconds (default {DEFAULT_TIMEOUT_SECS}, max {MAX_TIMEOUT_SECS}). Increase for extension installs or network probes.")
                    }
                }
            }),
            exposure: None,
            interrupt_policy: InterruptPolicy::Cancel,
            locks: Vec::new(),
            effect: CapabilityEffect::Immediate {
                reads: Vec::new(),
                writes: Vec::new(),
            },
            surface: proto::InvocationSurface::Direct,
        };

        Ok(CapabilityGroup {
            name: OPS_CONTROL_GROUP.to_owned(),
            interface: Some(interface),
            exposure: AgentExposure::Bot,
            claim: Some(CONTROL_GROUP_CLAIM.to_owned()),
            instructions: Some(CONTROL_GROUP_INSTRUCTIONS.to_owned()),
            entries: vec![om_tool],
            requires: Vec::new(),
        })
    }

    /// Builds the initial [`ExtensionRegistration`] frame for `oms-ext-ops`.
    pub fn registration(source: Source) -> Result<ExtensionRegistration> {
        let mut reg = ExtensionRegistration::new(source);
        reg.name = Some("Self-Administration Operations".to_owned());
        reg.description = Some(
            "Host-managed Control Plane administration extension exposing om CLI operations and operational skills"
                .to_owned(),
        );
        reg.version = Some(env!("CARGO_PKG_VERSION").to_owned());
        reg.platform = Some(current_platform_target());
        reg.capability_groups = vec![Self::capability_group()?];
        Ok(reg)
    }
}

#[async_trait]
impl ExtensionHandler for OpsHandler {
    async fn on_registered(&self, epoch: u64, reconnected: bool) {
        match build_remote_skills(&self.omachine).await {
            Ok(skills) => {
                let count = skills.len();
                if let Err(err) = self.sender.sync_skills(skills).await {
                    warn!(epoch, reconnected, error = %err, "failed to sync ops remote skills");
                } else {
                    info!(
                        epoch,
                        reconnected,
                        skills = count,
                        "synced ops remote skills"
                    );
                }
            }
            Err(err) => {
                warn!(epoch, reconnected, error = %err, "failed to upload ops remote skill blobs");
            }
        }
    }

    async fn invoke_capability(
        &self,
        group: &str,
        name: &str,
        args: Value,
        ctx: ExtensionCallContext,
    ) -> std::result::Result<CapabilityOutput, ExtensionHandlerError> {
        if group != OPS_CONTROL_GROUP || name != OPS_TOOL_OM {
            return Err(ExtensionHandlerError::not_found(format!(
                "unknown ops capability '{group}.{name}'"
            )));
        }

        let request: OmExecRequest = serde_json::from_value(args).map_err(|err| {
            ExtensionHandlerError::invalid_argument(format!("invalid arguments for om: {err}"))
        })?;

        match self.runner.execute(&request, ctx.cancel()).await {
            Ok(output) => Ok(output),
            Err(OpsError::InvalidArgument(msg)) => Ok(CapabilityOutput::error(vec![Part::text(
                format_capability_error("invalid_argument", &msg),
            )])),
            Err(OpsError::BlockedCommand(msg)) => Ok(CapabilityOutput::error(vec![Part::text(
                format_capability_error("blocked_command", &msg),
            )])),
            Err(OpsError::Timeout(msg)) => Ok(CapabilityOutput::error(vec![Part::text(
                format_capability_error("timeout", &msg),
            )])),
            Err(OpsError::Cancelled) => Err(ExtensionHandlerError::cancelled(
                "om command cancelled by caller",
            )),
            Err(OpsError::Execution(msg)) => Ok(CapabilityOutput::error(vec![Part::text(
                format_capability_error("execution_error", &msg),
            )])),
        }
    }
}
