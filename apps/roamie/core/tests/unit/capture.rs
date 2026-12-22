// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_roamie_core::{
    Result,
    capture::{CaptureBuffer, CaptureMode, FRAME_BYTES, SpeechSignal},
};
use om_ext_speech::wave::{HEADER_BYTES, MAX_CAPTURE_BYTES, check_capture};

fn frame(level: i16) -> Vec<u8> {
    level.to_le_bytes().repeat(FRAME_BYTES / 2)
}

const SILENCE: [u8; FRAME_BYTES] = [0; FRAME_BYTES];

#[test]
fn barge_in_keeps_the_first_syllable_and_signals_end_only_once() -> Result<()> {
    let mut capture = CaptureBuffer::new(CaptureMode::BargeIn);
    let start = frame(240);
    let speech = frame(-3100);
    for _ in 0..80 {
        assert_eq!(capture.accept_frame(&SILENCE, true)?.0, SpeechSignal::None);
    }
    capture.accept_frame(&start, true)?;
    for _ in 0..2 {
        assert_eq!(capture.accept_frame(&speech, true)?.0, SpeechSignal::None);
    }
    let (signal, level) = capture.accept_frame(&speech, true)?;
    assert_eq!(signal, SpeechSignal::Start);
    assert!((0.1..=1.0).contains(&level));
    for _ in 0..10 {
        assert_eq!(capture.accept_frame(&speech, true)?.0, SpeechSignal::None);
    }
    for _ in 0..31 {
        assert_eq!(capture.accept_frame(&SILENCE, true)?.0, SpeechSignal::None);
    }
    assert_eq!(capture.accept_frame(&SILENCE, true)?.0, SpeechSignal::End);
    assert!(capture.accept_frame(&speech, true).is_err());
    let wave = capture.finish_wave()?;
    assert!(check_capture(&wave).is_ok());
    assert_eq!(wave.len(), HEADER_BYTES + 54 * FRAME_BYTES);
    assert_eq!(
        &wave[HEADER_BYTES + 8 * FRAME_BYTES..HEADER_BYTES + 9 * FRAME_BYTES],
        start
    );
    assert_eq!(
        &wave[HEADER_BYTES + 9 * FRAME_BYTES..HEADER_BYTES + 10 * FRAME_BYTES],
        speech
    );
    Ok(())
}

#[test]
fn holding_never_auto_submits_or_uses_a_truncated_buffer() -> Result<()> {
    let speech = frame(2400);
    for overflow in [false, true] {
        let mut capture = CaptureBuffer::new(CaptureMode::Hold);
        for _ in 0..3 {
            capture.accept_frame(&speech, false)?;
        }
        for _ in 3..1500 {
            assert_eq!(capture.accept_frame(&SILENCE, false)?.0, SpeechSignal::None);
        }
        if overflow {
            assert_eq!(
                capture.accept_frame(&speech, false)?.0,
                SpeechSignal::TooLong
            );
            assert!(capture.finish_wave().is_err());
        } else {
            assert_eq!(capture.finish_wave()?.len(), MAX_CAPTURE_BYTES);
        }
    }
    Ok(())
}

#[test]
fn silence_taps_and_invalid_frames_do_not_create_an_utterance() -> Result<()> {
    let mut hands_free = CaptureBuffer::new(CaptureMode::HandsFree);
    for _ in 0..749 {
        assert_eq!(
            hands_free.accept_frame(&SILENCE, true)?.0,
            SpeechSignal::None
        );
    }
    assert_eq!(
        hands_free.accept_frame(&SILENCE, true)?.0,
        SpeechSignal::Timeout
    );
    assert!(hands_free.finish_wave().is_err());
    let mut hold = CaptureBuffer::new(CaptureMode::Hold);
    assert!(hold.accept_frame(&[], true).is_err());
    for _ in 0..10 {
        hold.accept_frame(&SILENCE, true)?;
    }
    assert!(hold.finish_wave().is_err());
    let mut tap = CaptureBuffer::new(CaptureMode::Hold);
    for _ in 0..4 {
        tap.accept_frame(&frame(3000), true)?;
    }
    assert!(tap.finish_wave().is_err());
    Ok(())
}

#[test]
fn echo_without_a_continuous_attack_does_not_interrupt_playback() -> Result<()> {
    let mut capture = CaptureBuffer::new(CaptureMode::BargeIn);
    let speech = frame(3600);
    let echo = frame(820);
    for _ in 0..100 {
        assert_eq!(capture.accept_frame(&speech, false)?.0, SpeechSignal::None);
        assert_eq!(capture.accept_frame(&echo, false)?.0, SpeechSignal::None);
    }
    assert!(capture.finish_wave().is_err());
    Ok(())
}
