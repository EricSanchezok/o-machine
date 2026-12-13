// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Runtime configuration diagnostics (`<namespace>.test_config`, backing `om embodied doctor`).

use proto::control::{DoctorCheck, DoctorStatus};

use crate::contract::{BodyTransportSpec, CerebellumListRequest, EmbodiedConfigTestReport};
use crate::handler::EmbodiedManager;

impl EmbodiedManager {
    #[allow(clippy::too_many_lines)]
    pub(super) async fn build_doctor_report(&self) -> EmbodiedConfigTestReport {
        let cfg = self
            .runtime_config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let ws_addr = self.ws_bound_addr().await.map(|a| a.to_string());
        let mut checks = Vec::with_capacity(4);

        let config_res = cfg.validate();
        checks.push(match &config_res {
            Ok(()) => DoctorCheck {
                name: "runtime_config".to_owned(),
                status: DoctorStatus::Pass,
                summary: format!(
                    "Runtime config valid (grace={}s, default_max_rate_hz={})",
                    cfg.disconnect_grace_secs, cfg.default_max_rate_hz
                ),
                details: None,
            },
            Err(err) => DoctorCheck {
                name: "runtime_config".to_owned(),
                status: DoctorStatus::Fail,
                summary: "Invalid embodied runtime configuration".to_owned(),
                details: Some(err.to_string()),
            },
        });

        let configured_ws = cfg
            .ws_listen_addr
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        checks.push(match (&ws_addr, configured_ws) {
            (Some(bound), _) => DoctorCheck {
                name: "reverse_ws_listener".to_owned(),
                status: DoctorStatus::Pass,
                summary: format!("Bound on {bound}"),
                details: None,
            },
            (None, Some(wanted)) => DoctorCheck {
                name: "reverse_ws_listener".to_owned(),
                status: DoctorStatus::Fail,
                summary: "Configured reverse-WS listener is not bound".to_owned(),
                details: Some(format!("configured ws_listen_addr: {wanted}")),
            },
            (None, None) => DoctorCheck {
                name: "reverse_ws_listener".to_owned(),
                status: DoctorStatus::Warn,
                summary: "Reverse-WS listener disabled (outbound transports only)".to_owned(),
                details: None,
            },
        });

        let cereb_list = self.cerebellums.list(&CerebellumListRequest::default());
        let open_circuits: Vec<String> = cereb_list
            .cerebellums
            .iter()
            .filter(|c| c.circuit_open)
            .map(|c| c.spec.id.clone())
            .collect();
        checks.push(if cereb_list.cerebellums.is_empty() {
            DoctorCheck {
                name: "cerebellums".to_owned(),
                status: DoctorStatus::Warn,
                summary: "0 cerebellums registered (Brain-only mode)".to_owned(),
                details: None,
            }
        } else if !open_circuits.is_empty() {
            DoctorCheck {
                name: "cerebellums".to_owned(),
                status: DoctorStatus::Warn,
                summary: format!(
                    "{} registered ({} circuit open)",
                    cereb_list.cerebellums.len(),
                    open_circuits.len()
                ),
                details: Some(format!("circuit open: {}", open_circuits.join(", "))),
            }
        } else {
            DoctorCheck {
                name: "cerebellums".to_owned(),
                status: DoctorStatus::Pass,
                summary: format!(
                    "{} registered, all circuits closed",
                    cereb_list.cerebellums.len()
                ),
                details: None,
            }
        });

        let specs = self.bodies.list_specs();
        let enabled_count = specs.iter().filter(|s| s.enabled).count();
        let disabled_count = specs.len().saturating_sub(enabled_count);
        let missing_tokens: Vec<String> = specs
            .iter()
            .filter(|s| {
                s.enabled
                    && matches!(s.transport, BodyTransportSpec::ReverseWs)
                    && !self.vault.has_body_token(&s.id)
            })
            .map(|s| s.id.clone())
            .collect();
        let online = self.bodies.online_body_count();
        let active = self.sessions.active_session_count();
        let disabled_suffix = if disabled_count > 0 {
            format!(", {disabled_count} disabled")
        } else {
            String::new()
        };
        checks.push(if missing_tokens.is_empty() {
            DoctorCheck {
                name: "bodies".to_owned(),
                status: DoctorStatus::Pass,
                summary: format!(
                    "{online}/{enabled_count} enabled online{disabled_suffix}, {active} active sessions"
                ),
                details: None,
            }
        } else {
            DoctorCheck {
                name: "bodies".to_owned(),
                status: DoctorStatus::Warn,
                summary: format!(
                    "{online}/{enabled_count} enabled online{disabled_suffix}, {active} active ({} missing reverse-WS token)",
                    missing_tokens.len()
                ),
                details: Some(format!("missing tokens: {}", missing_tokens.join(", "))),
            }
        });

        let ok = checks.iter().all(|c| c.status != DoctorStatus::Fail);
        let message = match config_res {
            Ok(()) if ok => format!(
                "embodied runtime configuration valid (ws_listen={}, grace={}s, cerebellums={}, bodies={})",
                ws_addr.as_deref().unwrap_or("disabled"),
                cfg.disconnect_grace_secs,
                cereb_list.cerebellums.len(),
                specs.len()
            ),
            Ok(()) => "embodied runtime checks reported failure (see checks)".to_owned(),
            Err(err) => err.to_string(),
        };
        EmbodiedConfigTestReport {
            ok,
            ws_listen_addr: ws_addr,
            message,
            checks,
        }
    }
}
