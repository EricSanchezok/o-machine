// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Read-only device inventory. A specific Body ID is mandatory for inspection.
//! No actuator, safety control, directive or raw perception crosses this boundary.
use super::{RuntimeError, RuntimeResult, ServiceView, Target};
use om_ext_embodied::{
    client::EmbodiedControlHandle,
    contract::{
        CONTROL_SESSION_INSPECT, CONTROL_SESSION_LIST, SessionListRequest, SessionSnapshot,
        SessionState,
    },
};
use proto::BotId;
use serde::Serialize;

const INTERFACE: &str = "embodied@1.0";

#[derive(Serialize)]
pub struct Device {
    body_id: String,
    display_name: String,
    kind_label: Option<String>,
    online: bool,
    state: SessionState,
    bound_bot_id: Option<BotId>,
    safety_locked: bool,
    last_perception_at_ms: Option<i64>,
    total_steps: String,
}

impl From<SessionSnapshot> for Device {
    fn from(session: SessionSnapshot) -> Self {
        Self {
            body_id: session.body_id,
            display_name: session.display_name,
            kind_label: session.kind_label,
            online: session.online,
            state: session.state,
            bound_bot_id: session.bound_bot_id,
            safety_locked: session.safety_locked,
            last_perception_at_ms: session.last_perception_at_ms,
            total_steps: session.total_steps.to_string(),
        }
    }
}

pub(super) async fn devices(target: Target<'_>) -> RuntimeResult<ServiceView> {
    target.require(INTERFACE, CONTROL_SESSION_LIST).await?;
    let client = EmbodiedControlHandle::new(target.client, target.namespace)?;
    let list = client.session_list(&SessionListRequest::default()).await?;
    Ok(ServiceView::Devices(
        list.sessions.into_iter().map(Device::from).collect(),
    ))
}
pub(super) async fn inspect(target: Target<'_>, body_id: String) -> RuntimeResult<ServiceView> {
    target.require(INTERFACE, CONTROL_SESSION_INSPECT).await?;
    let client = EmbodiedControlHandle::new(target.client, target.namespace)?;
    let session = client.session_inspect(&body_id).await?;
    if session.body_id != body_id {
        return Err(RuntimeError::Protocol);
    }
    Ok(ServiceView::Device(session.into()))
}
