// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The phone can choose an advertised voice and optional speed. Installation,
//! endpoint selection and provider credentials stay with the machine operator.

use std::collections::BTreeMap;

use om_ext_speech::{
    ACTIONS, INTERFACE, SpeechClient, SpeechState, SpeechStatus, valid_synthesis_speed,
};
use proto::{ConfigFieldType, ExtensionConfigPatchRequest, ExtensionConfigView};
use sdk::OMachineClient;
use serde::Serialize;
use serde_json::json;

use super::{require_service, select_service};
use crate::{
    RoamieError,
    contract::extension::ExtensionService,
    runtime::{
        RuntimeError, RuntimeResult, SessionHandle,
        extension::{instances, supervised_owner},
    },
};

#[derive(Serialize)]
pub struct SpeechDirectory {
    pub instances: Vec<String>,
    pub selected: Option<SpeechProfile>,
}

#[derive(Serialize)]
pub struct SpeechProfile {
    pub namespace: String,
    pub revision: String,
    pub recognition_state: SpeechState,
    pub synthesis_state: SpeechState,
    pub recognition_provider: String,
    pub synthesis_provider: String,
    pub recognition_model: String,
    pub synthesis_model: String,
    pub voice: String,
    pub voices: Vec<String>,
    pub voice_labels: BTreeMap<String, BTreeMap<String, String>>,
    pub synthesis_speed: Option<f64>,
    pub saved_revision: Option<String>,
    pub saved_voice: Option<String>,
    pub saved_synthesis_speed: Option<f64>,
}

impl SessionHandle {
    pub async fn speech_directory(
        &self,
        preferred: Option<String>,
    ) -> RuntimeResult<SpeechDirectory> {
        self.control(|client| async move {
            let services = instances(&client, INTERFACE, &ACTIONS).await?;
            let selected = match select_service(&services, preferred.as_deref()) {
                Some(service) => Some(profile(&client, service).await?),
                None => None,
            };
            Ok(SpeechDirectory {
                instances: services
                    .into_iter()
                    .map(|service| service.namespace)
                    .collect(),
                selected,
            })
        })
        .await
    }

    pub async fn change_shared_voice(
        &self,
        namespace: String,
        expected_revision: u64,
        voice: String,
        synthesis_speed: Option<f64>,
    ) -> RuntimeResult<SpeechProfile> {
        self.control(|client| async move {
            let service = require_service(&client, &namespace).await?;
            let owner = supervised_owner(&client, &service)
                .await?
                .ok_or(RuntimeError::PermissionDenied)?;
            let active = SpeechClient::new(&client, &namespace)?.status().await?;
            let before = client.extensions().config_get(owner.as_str()).await?;
            // The host has no compare-and-set. Reject both a stale form and a
            // saved revision that hasn't yet reached the running extension.
            if before.extension_id != owner
                || before.revision != expected_revision
                || active.revision != expected_revision
            {
                return Err(RoamieError::StaleOperation.into());
            }
            let patch = preferences_patch(&before, &active, &voice, synthesis_speed)?;
            let saved = client.extensions().config_patch(&patch).await?.config;
            let current = profile(&client, &service).await?;
            if saved.extension_id != owner
                || current.saved_revision != Some(saved.revision.to_string())
                || patch.set.contains_key("voice") && current.saved_voice.as_deref() != Some(&voice)
                || synthesis_speed.is_some() && current.saved_synthesis_speed != synthesis_speed
            {
                return Err(RoamieError::StaleOperation.into());
            }
            Ok(current)
        })
        .await
    }
}

fn editable(config: &ExtensionConfigView, name: &str, kind: ConfigFieldType) -> bool {
    config.schema.field(name).is_some_and(|field| {
        !field.secret
            && field.field_type == kind
            && field.visible_when.as_ref().is_none_or(|condition| {
                condition.matches(config.effective_values.get(&condition.field))
            })
    })
}

fn preferences_patch(
    config: &ExtensionConfigView,
    active: &SpeechStatus,
    voice: &str,
    speed: Option<f64>,
) -> RuntimeResult<ExtensionConfigPatchRequest> {
    if active.synthesis_state != SpeechState::Configured
        || !active.voices.iter().any(|id| id == voice)
        || !editable(config, "voice", ConfigFieldType::String)
    {
        return Err(RoamieError::InvalidTransition.into());
    }
    let mut set = BTreeMap::new();
    if voice != active.voice {
        set.insert("voice".into(), json!(voice));
    }
    if let Some(speed) = speed {
        if !valid_synthesis_speed(speed)
            || active.synthesis_speed.is_none()
            || !editable(config, "synthesis_speed", ConfigFieldType::Number)
        {
            return Err(RoamieError::InvalidTransition.into());
        }
        if Some(speed) != active.synthesis_speed {
            set.insert("synthesis_speed".into(), json!(speed));
        }
    }
    if set.is_empty() {
        return Err(RoamieError::InvalidTransition.into());
    }
    Ok(ExtensionConfigPatchRequest {
        id: config.extension_id.clone(),
        set,
        unset: std::collections::BTreeSet::new(),
    })
}

async fn profile(
    client: &OMachineClient,
    service: &ExtensionService,
) -> RuntimeResult<SpeechProfile> {
    let status = SpeechClient::new(client, &service.namespace)?
        .status()
        .await?;
    let mut profile = SpeechProfile {
        namespace: service.namespace.clone(),
        revision: status.revision.to_string(),
        recognition_state: status.recognition_state,
        synthesis_state: status.synthesis_state,
        recognition_provider: status.recognition_provider,
        synthesis_provider: status.synthesis_provider,
        recognition_model: status.recognition_model,
        synthesis_model: status.synthesis_model,
        voice: status.voice,
        voices: status.voices,
        voice_labels: status.voice_labels,
        synthesis_speed: status.synthesis_speed,
        saved_voice: None,
        saved_revision: None,
        saved_synthesis_speed: None,
    };
    // Management is optional. An external service can support previews even if
    // the operator's configuration API isn't available to this client.
    if let Ok(Some(owner)) = supervised_owner(client, service).await
        && let Ok(config) = client.extensions().config_get(owner.as_str()).await
        && config.extension_id == owner
        && editable(&config, "voice", ConfigFieldType::String)
    {
        profile.saved_revision = Some(config.revision.to_string());
        // A deployment may use its first suggestion without explicitly saving a voice.
        profile.saved_voice = config
            .effective_values
            .get("voice")
            .and_then(serde_json::Value::as_str)
            .map(String::from)
            .or_else(|| (config.revision == status.revision).then(|| profile.voice.clone()));
        if editable(&config, "synthesis_speed", ConfigFieldType::Number) {
            profile.saved_synthesis_speed = config
                .effective_values
                .get("synthesis_speed")
                .and_then(serde_json::Value::as_f64);
        } else {
            // A voice-only schema cannot persist a rate. Keep the service's
            // current rate for playback instead of offering an unsavable edit.
            profile.synthesis_speed = None;
        }
    }
    Ok(profile)
}
