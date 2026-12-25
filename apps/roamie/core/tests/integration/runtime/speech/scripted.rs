// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Script individual control responses while exercising the real gateway and phone runtime.

use async_trait::async_trait;
use kernel::gateway::{ControlContext, ControlNamespace};
use o_machine_roamie_core::{
    contract::{
        machine::{MachineProfile, SessionId},
        voice::SpeechAvailability,
    },
    runtime::{AudioRequest, HostState, RoamieRuntime, RuntimeConfig},
    storage::{CredentialKind, LocalStore, Pairing, SecretBytes},
};
use proto::{ControlActionSpec, ControlServiceSpec, InterfaceContract, PlaneAccess, Value};
use serde_json::json;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
use tokio::sync::{mpsc, oneshot};

use super::super::host;
use crate::{
    harness::{DeviceVault, TestResult},
    local_storage::layout,
};

struct ScriptedResponse {
    result: kernel::Result<Value>,
    barrier: Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>,
}

#[derive(Default)]
pub(in super::super) struct ScriptedSpeech {
    requests: Mutex<Vec<(String, Value)>>,
    replies: Mutex<VecDeque<ScriptedResponse>>,
}

impl ScriptedSpeech {
    pub(in super::super) fn take_requests(&self) -> Vec<(String, Value)> {
        std::mem::take(
            &mut *self
                .requests
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    pub(in super::super) fn push(&self, result: kernel::Result<Value>) {
        self.replies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back(ScriptedResponse {
                result,
                barrier: None,
            });
    }

    pub(in super::super) fn hold(
        &self,
        result: kernel::Result<Value>,
    ) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (arrived_tx, arrived_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        self.replies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back(ScriptedResponse {
                result,
                barrier: Some((arrived_tx, release_rx)),
            });
        (arrived_rx, release_tx)
    }
}

#[async_trait]
impl ControlNamespace for ScriptedSpeech {
    async fn handle(
        &self,
        action: &str,
        payload: Value,
        _ctx: ControlContext,
    ) -> kernel::Result<Value> {
        self.requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((action.to_owned(), payload));
        let next = self
            .replies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop_front()
            .ok_or_else(|| kernel::KernelError::InvalidArgument("unexpected speech call".into()))?;
        if let Some((arrived, release)) = next.barrier {
            let _ = arrived.send(());
            let _ = release.await;
        }
        next.result
    }
}

pub(in super::super) fn speech_spec(namespace: &str, progressive: bool) -> ControlServiceSpec {
    let mut actions = vec![
        ControlActionSpec::new("status", "status"),
        ControlActionSpec::new("recognize", "recognize"),
        ControlActionSpec::new("synthesize", "synthesize"),
        ControlActionSpec::new("preview", "preview"),
    ];
    if progressive {
        actions.push(ControlActionSpec::new("synthesize_next", "synthesize_next"));
    }
    let mut spec = ControlServiceSpec::new(namespace).with_actions(actions);
    spec.interface = InterfaceContract::parse("speech@1.1").ok();
    spec
}

pub(in super::super) fn status_payload() -> Value {
    json!({
        "configured": true,
        "revision": 3,
        "voice": "Cherry",
        "voices": ["Cherry"],
        "provider": "mock",
        "recognition_model": "asr",
        "synthesis_model": "tts",
        "recognition_provider": "mock",
        "synthesis_provider": "mock",
        "recognition_state": "configured",
        "synthesis_state": "configured",
        "synthesis_speed": 1.0,
        "voice_labels": {}
    })
}

pub(in super::super) fn voice_host(allow_background_playback: bool) -> HostState {
    let mut state = host();
    state.device.voice.microphone_permitted = true;
    state.device.voice.allow_background_playback = allow_background_playback;
    state.device.voice.recognition = SpeechAvailability::OnlineOnly;
    state.device.voice.playback = SpeechAvailability::OnlineOnly;
    state
}

pub(in super::super) async fn open_loopback_full(
    root: &std::path::Path,
    id: &SessionId,
    endpoints: Vec<String>,
) -> TestResult<(
    RoamieRuntime,
    Pairing,
    mpsc::UnboundedReceiver<AudioRequest>,
)> {
    let dirs = layout(root)?;
    let vault = Arc::new(DeviceVault::default());
    let mut store = LocalStore::open(&dirs)?;
    let pairing = store.register_pairing(MachineProfile {
        channel: id.channel.clone(),
        display_name: "Personal".to_owned(),
        planes: PlaneAccess {
            data: true,
            control: true,
            extension: false,
        },
    })?;
    store.set_credential(
        &pairing,
        CredentialKind::BearerToken,
        Some(&SecretBytes::new(b"roamie-loopback-full".to_vec())?),
        vault.as_ref(),
    )?;
    let (audio_tx, effects) = mpsc::unbounded_channel();
    let runtime = RoamieRuntime::open(
        dirs,
        vault,
        voice_host(true),
        RuntimeConfig::default(),
        move |request| {
            let _ = audio_tx.send(request);
        },
    )
    .await?;
    runtime.set_endpoints(&pairing, endpoints).await?;
    Ok((runtime, pairing, effects))
}
