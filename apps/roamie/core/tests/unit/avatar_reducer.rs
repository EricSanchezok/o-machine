// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::fixtures::{TestResult, session};
use o_machine_roamie_core::contract::{
    avatar::AvatarIntent,
    voice::{VoiceEffect, VoiceInputFormat, VoiceInteractionMode},
};

#[test]
fn presentation_tracks_native_capture_and_interruptions() -> TestResult {
    let (mut chat, id) = session()?;
    assert_eq!(chat.snapshot().avatar, AvatarIntent::Idle);
    let VoiceEffect::StartCapture { operation_id, .. } = chat.start_voice_capture(
        VoiceInteractionMode::PushToTalk,
        VoiceInputFormat::Dictation,
        &id,
    )?
    else {
        return Err("expected capture".into());
    };
    assert_eq!(chat.snapshot().avatar, AvatarIntent::Listening);
    chat.finish_voice_capture(operation_id, &id)?;
    assert_eq!(chat.snapshot().avatar, AvatarIntent::Transcribing);
    chat.interrupt_voice(&id)?;
    assert_eq!(chat.snapshot().avatar, AvatarIntent::Idle);
    Ok(())
}
