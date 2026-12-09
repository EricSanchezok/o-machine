// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Trusted host-owned Control Plane service mounted under `"host"` (`host.doctor`).

use std::path::PathBuf;

use async_trait::async_trait;
use kernel::gateway::{ControlContext, ControlNamespace};
use kernel::{KernelError, StoreErrorKind};
use proto::control::{ControlActionSpec, ControlServiceSpec};
use proto::{Actor, ContractVersion, HOST_CONTROL_NAMESPACE, InterfaceContract, Value};
use serde_json::json;

use crate::cli::ops::{DoctorArgs, LiveDoctorContext, execute_doctor_with_live};

/// Host-owned Control Plane handler exposing operator-only daemon diagnostics (`"host.doctor"`).
#[derive(Debug, Clone)]
pub struct HostControlService {
    data_dir: PathBuf,
    config_path: Option<PathBuf>,
    live: Option<LiveDoctorContext>,
}

impl HostControlService {
    /// Creates a [`HostControlService`] inspecting `data_dir` and optional explicit `config_path`.
    #[must_use]
    pub const fn new(data_dir: PathBuf, config_path: Option<PathBuf>) -> Self {
        Self {
            data_dir,
            config_path,
            live: None,
        }
    }

    /// Attaches live daemon runtime context so `host.doctor` reflects active `OracleRouter`
    /// overlays and CLI `--external-extension` bindings alongside on-disk `config.toml` checks.
    #[must_use]
    pub(crate) fn with_live_context(mut self, live: LiveDoctorContext) -> Self {
        self.live = Some(live);
        self
    }

    /// Declarative [`ControlServiceSpec`] mounted on `Gateway::register_host_control_service`.
    #[must_use]
    pub fn control_service_spec() -> ControlServiceSpec {
        let mut spec = ControlServiceSpec::new(HOST_CONTROL_NAMESPACE)
            .with_description("Host daemon read-only diagnostics and operational health checks")
            .with_actions(vec![
                ControlActionSpec::new(
                    "doctor",
                    "Run strictly read-only host diagnostic checks (config, keystore, vault, SQLite, extensions, disk)",
                )
                .with_input_schema(json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                })),
            ]);
        if let Ok(iface) =
            InterfaceContract::new(HOST_CONTROL_NAMESPACE, ContractVersion::new(1, 0))
        {
            spec = spec.with_interface(iface);
        }
        spec
    }
}

#[async_trait]
impl ControlNamespace for HostControlService {
    async fn handle(
        &self,
        action: &str,
        payload: Value,
        ctx: ControlContext,
    ) -> kernel::Result<Value> {
        if !matches!(ctx.actor, Actor::Control { .. }) {
            return Err(KernelError::Unauthorized(format!(
                "host.{action} is strictly restricted to operator control tokens"
            )));
        }
        match action {
            "doctor" => {
                let is_empty =
                    payload.is_null() || payload.as_object().is_some_and(serde_json::Map::is_empty);
                if !is_empty {
                    return Err(KernelError::InvalidArgument(
                        "host.doctor accepts an empty object '{}' only".to_owned(),
                    ));
                }
                let args = DoctorArgs {
                    data_dir: self.data_dir.clone(),
                    config: self.config_path.clone(),
                    json: false,
                };
                let live = self.live.clone();
                let report = tokio::task::spawn_blocking(move || {
                    execute_doctor_with_live(&args, live.as_ref())
                })
                .await
                .map_err(|err| {
                    KernelError::store(
                        StoreErrorKind::Internal,
                        format!("host.doctor worker task failed: {err}"),
                    )
                })?;
                serde_json::to_value(&report).map_err(|err| {
                    KernelError::store(
                        StoreErrorKind::Serialization,
                        format!("serialize host.doctor report failed: {err}"),
                    )
                })
            }
            other => Err(KernelError::InvalidArgument(format!(
                "unknown host control action '{other}'"
            ))),
        }
    }
}
