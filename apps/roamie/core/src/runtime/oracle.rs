// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! These are machine-wide defaults. Expose no provider credentials, arbitrary config
//! fields or endpoints. A read before and after the write detects observed conflicts,
//! but cannot make the server's config.patch atomic with the preceding read.

use super::{RuntimeResult, SessionHandle};
use crate::{RoamieError, contract::oracle::ModelChoices};
use proto::{
    identity::FieldPatch,
    runtime::{RuntimeConfigPatch, RuntimeConfigView},
};
use sdk::OMachineClient;
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
pub struct ModelSettings {
    pub default_model: String,
    pub bot_model: Option<String>,
    pub choices: ModelChoices,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum ModelSlot {
    Default,
    Bot,
}

impl ModelSettings {
    fn current(&self, slot: ModelSlot) -> Option<&str> {
        match slot {
            ModelSlot::Default => Some(&self.default_model),
            ModelSlot::Bot => self.bot_model.as_deref(),
        }
    }

    fn from(view: RuntimeConfigView, choices: ModelChoices) -> Self {
        Self {
            default_model: view.default_model,
            bot_model: view.bot_model,
            choices,
        }
    }

    async fn read(client: &OMachineClient) -> RuntimeResult<Self> {
        let inventory = client.runtime().models().await?;
        // The router looks up aliases first, then splits a qualified ID on its first
        // slash. A bare ID may select a different vendor or contain its own slash.
        let mut model_ids = inventory
            .models
            .into_iter()
            .filter(|model| {
                !model.vendor.is_empty() && !model.vendor.contains('/') && !model.id.is_empty()
            })
            .map(|model| format!("{}/{}", model.vendor, model.id))
            .filter(|id| !inventory.route_aliases.contains(id))
            .collect::<Vec<_>>();
        model_ids.sort_unstable();
        model_ids.dedup();
        let choices = ModelChoices {
            model_ids,
            route_aliases: inventory.route_aliases,
        };
        Ok(Self::from(client.config().get().await?, choices))
    }

    fn patch(&self, slot: ModelSlot, target: Option<String>) -> RuntimeResult<RuntimeConfigPatch> {
        if let Some(model) = &target
            && (model.trim().is_empty()
                || (!self.choices.model_ids.contains(model)
                    && !self.choices.route_aliases.contains(model)))
        {
            return Err(RoamieError::InvalidTransition.into());
        }
        let mut update = RuntimeConfigPatch::default();
        match slot {
            ModelSlot::Default => {
                update.default_model = Some(target.ok_or(RoamieError::InvalidTransition)?);
            }
            ModelSlot::Bot => update.bot_model = target.map_or(FieldPatch::Clear, FieldPatch::Set),
        }
        Ok(update)
    }
}

#[derive(Serialize)]
pub struct ModelChange {
    pub settings: ModelSettings,
    pub confirmed: bool,
}

impl SessionHandle {
    pub async fn model_settings(&self) -> RuntimeResult<ModelSettings> {
        self.control(|client| async move { ModelSettings::read(&client).await })
            .await
    }

    pub async fn change_model(
        &self,
        slot: ModelSlot,
        expected: Option<String>,
        target: Option<String>,
    ) -> RuntimeResult<ModelChange> {
        self.control(|client| async move {
            let before = ModelSettings::read(&client).await?;
            if before.current(slot) != expected.as_deref() || expected == target {
                return Ok(ModelChange {
                    confirmed: before.current(slot) == target.as_deref(),
                    settings: before,
                });
            }
            let update = before.patch(slot, target.clone())?;
            client.config().patch(&update).await?;
            let current = ModelSettings::read(&client).await?;
            Ok(ModelChange {
                confirmed: current.current(slot) == target.as_deref(),
                settings: current,
            })
        })
        .await
    }
}
