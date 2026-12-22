// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_roamie_ffi::{
    BridgeError,
    capture::{CaptureMode, SpeechCapture},
};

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
