// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `bot.{roster,get,query,spawn,patch,talk,stop,close}` specialist Bot domain sub-client.

use proto::BotId;
use proto::control::{BotSpawnRequest, BotTalkReceipt, BotTalkRequest};
use proto::store::{BotPage, BotPatch, BotQuery, BotRecord, BotSummary};
use serde_json::json;

use super::{decode_field, decode_value};
use crate::client::OMachineClient;
use crate::error::{GatewayError, Result};

/// Zero-cost borrowed sub-client for specialist Bot Control Plane RPCs (`bot.*`).
#[derive(Debug, Clone, Copy)]
pub struct BotsApi<'a>(pub(super) &'a OMachineClient);

impl BotsApi<'_> {
    /// Lists active specialist Bots from the live roster (`"bot.roster"`).
    pub async fn roster(&self) -> Result<Vec<BotSummary>> {
        let payload = self.0.control_ok("bot.roster", json!({})).await?;
        decode_field("bot.roster", payload, "bots")
    }

    /// Fetches a full specialist [`BotRecord`] by [`BotId`] (`"bot.get"`).
    pub async fn get(&self, bot_id: &BotId) -> Result<Option<BotRecord>> {
        let payload = self
            .0
            .control_ok("bot.get", json!({ "bot_id": bot_id }))
            .await?;
        decode_field("bot.get", payload, "bot")
    }

    /// Queries specialist Bots with status filter, keyword search, and keyset pagination (`"bot.query"`).
    pub async fn query(&self, query: &BotQuery) -> Result<BotPage> {
        let req = serde_json::to_value(query)
            .map_err(|err| GatewayError::Codec(format!("serialize BotQuery failed: {err}")))?;
        let payload = self.0.control_ok("bot.query", req).await?;
        decode_value("bot.query", payload)
    }

    /// Creates a new specialist Bot and optionally delivers initial task parts (`"bot.spawn"`).
    pub async fn spawn(&self, req: &BotSpawnRequest) -> Result<BotRecord> {
        let body = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!("serialize BotSpawnRequest failed: {err}"))
        })?;
        let payload = self.0.control_ok("bot.spawn", body).await?;
        decode_field("bot.spawn", payload, "bot")
    }

    /// Partially updates a non-`Closed` specialist Bot's profile and/or [`proto::policy::BotPolicy`]
    /// (`"bot.patch"`), returning its updated [`BotRecord`].
    pub async fn patch(&self, bot_id: &BotId, patch: &BotPatch) -> Result<BotRecord> {
        let mut body = serde_json::to_value(patch)
            .map_err(|err| GatewayError::Codec(format!("serialize BotPatch failed: {err}")))?;
        let obj = body.as_object_mut().ok_or_else(|| {
            GatewayError::Codec("serialized BotPatch must be a JSON object".to_owned())
        })?;
        obj.insert("bot_id".to_owned(), json!(bot_id));
        let payload = self.0.control_ok("bot.patch", body).await?;
        decode_field("bot.patch", payload, "bot")
    }

    /// Delivers multimodal message parts (`0ms` non-blocking) to a specialist Bot (`"bot.talk"`),
    /// returning its [`BotTalkReceipt`] (including idempotency `created` status).
    pub async fn talk(&self, req: &BotTalkRequest) -> Result<BotTalkReceipt> {
        let body = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!("serialize BotTalkRequest failed: {err}"))
        })?;
        let payload = self.0.control_ok("bot.talk", body).await?;
        decode_value("bot.talk", payload)
    }

    /// Stops an actively running specialist Bot (`"bot.stop"`), returning `true` if a turn was aborted.
    pub async fn stop(&self, bot_id: &BotId) -> Result<bool> {
        let payload = self
            .0
            .control_ok("bot.stop", json!({ "bot_id": bot_id }))
            .await?;
        decode_field("bot.stop", payload, "stopped")
    }

    /// Permanently closes a specialist Bot (`"bot.close"`), returning its updated [`BotRecord`].
    pub async fn close(&self, bot_id: &BotId) -> Result<BotRecord> {
        let payload = self
            .0
            .control_ok("bot.close", json!({ "bot_id": bot_id }))
            .await?;
        decode_field("bot.close", payload, "bot")
    }
}
