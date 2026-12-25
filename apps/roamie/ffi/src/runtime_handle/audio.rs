// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Failed queue admission has no later native completion. Retire the original
//! operation asynchronously without blocking the worker or retaining its owner.

use super::RoamieRuntimeHandle;
use crate::{callbacks::AudioSink, executor::executor};
use o_machine_roamie_core::{
    contract::voice::VoiceEffect,
    runtime::{AudioRequest, VoiceAction},
};
use std::sync::{OnceLock, Weak};

pub(super) fn dispatch_audio(
    owner: &OnceLock<Weak<RoamieRuntimeHandle>>,
    sink: &dyn AudioSink,
    request: AudioRequest,
) {
    let operation = match request.effect {
        VoiceEffect::StartCapture { operation_id, .. }
        | VoiceEffect::TranscribeUtterance { operation_id, .. }
        | VoiceEffect::FinishCapture { operation_id, .. }
        | VoiceEffect::PlayReply { operation_id, .. } => Some(operation_id),
        VoiceEffect::StopCapture { .. } | VoiceEffect::StopAudio => None,
    };
    let expected = request.session_id.clone();
    if sink.dispatch(request.into()).is_ok() {
        return;
    }
    if let Some(operation) = operation
        && let Some(owner) = owner.get().and_then(Weak::upgrade)
        && let Some(session) = owner.runtime.current_session()
        && session.id() == &expected
        && let Ok(pool) = executor()
    {
        pool.spawn(async move {
            let _ = session.voice(VoiceAction::Failed(operation)).await;
        });
    }
}
