// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `slot.{list,put,delete}` static prompt slot domain sub-client.

use proto::runtime::StaticSlot;
use serde_json::json;

use super::decode_field;
use crate::client::OMachineClient;
use crate::error::Result;

/// Zero-cost borrowed sub-client for static prompt slot RPCs (`slot.*`).
#[derive(Debug, Clone, Copy)]
pub struct SlotsApi<'a>(pub(super) &'a OMachineClient);

impl SlotsApi<'_> {
    /// Lists active static prompt slots (`"slot.list"`).
    pub async fn list(&self) -> Result<Vec<StaticSlot>> {
        let payload = self.0.control_ok("slot.list", json!({})).await?;
        decode_field("slot.list", payload, "slots")
    }

    /// Creates or updates a static prompt slot (`"slot.put"`). When updating an existing slot,
    /// omits `exposure` so its current [`proto::capability::AgentExposure`] is preserved (new
    /// slots default to `Both`), returning active slot count.
    pub async fn put(&self, slot_id: &str, content: &str) -> Result<usize> {
        let payload = self
            .0
            .control_ok(
                "slot.put",
                json!({
                    "slot_id": slot_id,
                    "content": content,
                }),
            )
            .await?;
        decode_field("slot.put", payload, "slots_count")
    }

    /// Creates or updates a [`StaticSlot`] including its [`proto::AgentExposure`] (`"slot.put"`),
    /// returning total active slot count.
    pub async fn put_slot(&self, slot: &StaticSlot) -> Result<usize> {
        let payload = self
            .0
            .control_ok(
                "slot.put",
                json!({
                    "slot_id": slot.slot_id,
                    "content": slot.content,
                    "exposure": slot.exposure,
                }),
            )
            .await?;
        decode_field("slot.put", payload, "slots_count")
    }

    /// Deletes a static prompt slot (`"slot.delete"`), returning `true` when it existed.
    pub async fn delete(&self, slot_id: &str) -> Result<bool> {
        let payload = self
            .0
            .control_ok("slot.delete", json!({ "slot_id": slot_id }))
            .await?;
        decode_field("slot.delete", payload, "removed")
    }
}
