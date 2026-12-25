// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_roamie_ffi::{
    BridgeError, FailureCode,
    capture::{CaptureMode, SpeechCapture, SpeechSignal},
};

const NI_HAO: &[u8] = include_bytes!("../../../core/tests/fixtures/nihao.wav");

#[test]
fn cancelled_and_consumed_captures_never_release_audio_again() -> Result<(), BridgeError> {
    let frame = i16::MIN.to_le_bytes().repeat(320);
    for cancelled in [true, false] {
        let capture = SpeechCapture::new(CaptureMode::Hold);
        for _ in 0..5 {
            capture.accept_frame(frame.clone(), false)?;
        }
        if cancelled {
            capture.discard();
            capture.discard();
        } else {
            assert_eq!(capture.finish_wave()?.len(), 3244);
        }
        capture.playback_finished();
        assert!(capture.finish_wave().is_err());
        assert!(capture.accept_frame(frame.clone(), true).is_err());
    }
    Ok(())
}

#[test]
fn hands_free_capture_coordinates_playback_and_reports_audio_too_long() -> Result<(), BridgeError> {
    let capture = SpeechCapture::new(CaptureMode::HandsFree);
    assert!(capture.prepare_playback());
    assert!(!capture.prepare_playback());
    capture.playback_started();
    let word = &NI_HAO[44..][..15 * 640];
    let silence = vec![0_u8; 640];
    let mut paused = false;
    let mut started = false;
    for frame in word.as_chunks::<640>().0.iter().cycle().take(40) {
        let obs = capture.accept_frame(frame.to_vec(), true)?;
        paused |= obs.pause_playback;
        if obs.signal == SpeechSignal::Start {
            started = true;
            break;
        }
    }
    assert!(paused && started);
    capture.playback_finished();
    let mut ended = false;
    for _ in 0..120 {
        if capture.accept_frame(silence.clone(), true)?.signal == SpeechSignal::End {
            ended = true;
            break;
        }
    }
    assert!(ended);
    // An unconsumed completed utterance blocks a new playback until transcribed.
    assert!(!capture.prepare_playback());
    capture.discard();
    assert_eq!(
        capture
            .accept_frame(silence, true)
            .err()
            .map(|error| error.failure().code),
        Some(FailureCode::StaleOperation)
    );
    Ok(())
}
