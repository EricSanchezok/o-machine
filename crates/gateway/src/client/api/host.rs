// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Host daemon diagnostics domain sub-client (`host.doctor`).

use proto::control::DoctorReport;
use serde_json::json;

use super::decode_value;
use crate::client::OMachineClient;
use crate::error::Result;

/// Zero-cost borrowed sub-client for host-owned daemon operations (`host.*`).
#[derive(Debug, Clone, Copy)]
pub struct HostApi<'a>(pub(super) &'a OMachineClient);

impl HostApi<'_> {
    /// Runs strictly read-only host diagnostics on the connected daemon (`"host.doctor"`).
    pub async fn doctor(&self) -> Result<DoctorReport> {
        let payload = self.0.control_ok("host.doctor", json!({})).await?;
        decode_value("host.doctor", payload)
    }
}
