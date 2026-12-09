// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Control Plane reflection and direct RPC invocation:
//! `om control { list | inspect | call }`.

use clap::{Subcommand, ValueEnum};
use proto::Value;
use sdk::ControlListScope;
use serde_json::json;

use crate::cli::ui::{print_control_service_detail, print_control_services_table, print_json};
use crate::error::{CliError, Result};
use crate::target::{ConnectionTarget, TargetOptions};

/// CLI filter scope mapping 1:1 to [`ControlListScope`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ControlScopeArg {
    /// All Control Plane services (kernel built-ins + host services + mounted extensions).
    All,
    /// Built-in kernel and trusted host Control Plane services (`oracle`, `host`, `ext`, ...).
    Kernel,
    /// Live extension-mounted Control Plane services only.
    Extensions,
}

impl From<ControlScopeArg> for ControlListScope {
    fn from(value: ControlScopeArg) -> Self {
        match value {
            ControlScopeArg::All => Self::All,
            ControlScopeArg::Kernel => Self::Kernel,
            ControlScopeArg::Extensions => Self::Extensions,
        }
    }
}

/// Subcommands under `om control`.
#[derive(Debug, Subcommand)]
pub enum ControlCommand {
    /// List Control Plane services, owners, descriptions, and declared actions (`control.list`).
    List {
        /// Filter catalog scope (`all`, `kernel`, or `extensions`).
        #[arg(long, value_enum, default_value_t = ControlScopeArg::All)]
        scope: ControlScopeArg,
        /// Optional exact Control Plane namespace filter (e.g. `timeline`, `workspace`).
        #[arg(long)]
        namespace: Option<String>,
    },
    /// Inspect one Control Plane service's actions and JSON input schemas (`control.list`).
    Inspect {
        /// Exact Control Plane namespace to inspect (e.g. `timeline`, `token`, `host`).
        namespace: String,
    },
    /// Invoke any Control Plane operation (`status` or `<namespace>.<action> [payload_json]`).
    Call {
        /// Qualified Control Plane operation (e.g. `timeline.context`, `host.doctor`, `mcp.list`, or `status`).
        op: String,
        /// Optional JSON request payload (defaults to `{}`).
        payload: Option<String>,
    },
}

/// Executes a `control` subcommand.
pub async fn run_control(
    target_opts: &TargetOptions,
    cmd: ControlCommand,
    json_out: bool,
) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    match cmd {
        ControlCommand::List { scope, namespace } => {
            let services = target
                .client
                .runtime()
                .controls_filtered(scope.into(), namespace.as_deref())
                .await?;
            if json_out {
                print_json(&json!({ "services": services }))?;
            } else {
                print_control_services_table(&services);
            }
        }
        ControlCommand::Inspect { namespace } => {
            let ns = namespace.trim();
            if ns.is_empty() {
                return Err(CliError::InvalidArgument(
                    "namespace must not be empty".to_owned(),
                ));
            }
            let services = target
                .client
                .runtime()
                .controls_filtered(ControlListScope::All, Some(ns))
                .await?;
            let Some(service) = services.into_iter().next() else {
                return Err(CliError::InvalidArgument(format!(
                    "control service '{ns}' not found (run 'om control list' to inspect available namespaces)"
                )));
            };
            if json_out {
                print_json(&service)?;
            } else {
                print_control_service_detail(&service);
            }
        }
        ControlCommand::Call { op, payload } => {
            let trimmed = op.trim();
            if trimmed != "status" {
                let Some((ns, action)) = trimmed.split_once('.') else {
                    return Err(CliError::InvalidArgument(format!(
                        "operation '{op}' must be 'status' or formatted as '<namespace>.<action>'"
                    )));
                };
                if ns.is_empty() || action.is_empty() {
                    return Err(CliError::InvalidArgument(format!(
                        "operation '{op}' must have non-empty namespace and action"
                    )));
                }
            }
            let parsed_payload: Value = match payload.as_deref() {
                Some(raw) => serde_json::from_str(raw).map_err(|err| {
                    CliError::InvalidArgument(format!("invalid JSON payload: {err}"))
                })?,
                None => json!({}),
            };
            let response = target.client.control_ok(trimmed, parsed_payload).await?;
            print_json(&response)?;
        }
    }
    Ok(())
}
