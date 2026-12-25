// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_roamie_core::{
    Result,
    capture::{CAPTURE_LIMIT_MS, CaptureBuffer, CaptureMode, FRAME_BYTES, SpeechSignal},
};
use om_ext_speech::wave::{HEADER_BYTES, MAX_CAPTURE_BYTES, check_capture};

const SILENCE: [u8; FRAME_BYTES] = [0; FRAME_BYTES];
const NI_HAO: &[u8] = include_bytes!("../fixtures/nihao.wav");

fn utterance(divisor: i16) -> Vec<u8> {
    let mut audio: Vec<u8> = NI_HAO[HEADER_BYTES..]
        .as_chunks::<2>()
        .0
        .iter()
        .flat_map(|bytes| (i16::from_le_bytes(*bytes) / divisor).to_le_bytes())
        .collect();
    audio.resize(
        audio.len().next_multiple_of(FRAME_BYTES) + FRAME_BYTES * 50,
        0,
    );
    audio
}

#[test]
fn keeps_quiet_speech_and_its_first_syllable_after_a_long_pause() -> Result<()> {
    let mut capture = CaptureBuffer::new(CaptureMode::HandsFree);
    for _ in 0..1_500 {
        let observation = capture.accept_frame(&SILENCE, true)?;
        assert_eq!(observation.signal, SpeechSignal::None);
        assert_eq!(observation.elapsed_ms, 0);
        assert!(!observation.pause_playback);
    }
    let speech = utterance(32);
    let mut boundaries = vec![];
    for frame in speech.as_chunks::<FRAME_BYTES>().0 {
        let observation = capture.accept_frame(frame, true)?;
        if observation.signal != SpeechSignal::None {
            boundaries.push(observation.signal);
        }
        if observation.signal == SpeechSignal::End {
            break;
        }
    }
    assert_eq!(boundaries, [SpeechSignal::Start, SpeechSignal::End]);
    assert!(capture.accept_frame(&SILENCE, true).is_err());
    let recorded = capture.finish_wave()?;
    assert!(check_capture(&recorded).is_ok());
    let words = &speech[..NI_HAO.len() - HEADER_BYTES];
    assert!(
        recorded[HEADER_BYTES..]
            .windows(words.len())
            .any(|slice| slice == words)
    );
    Ok(())
}

#[test]
fn a_word_straddling_playback_completion_keeps_its_onset_and_samples() -> Result<()> {
    let speech = utterance(16);
    for boundary in [0, 5, 9, 11, 20] {
        let mut call = CaptureBuffer::new(CaptureMode::BargeIn);
        let mut listening = CaptureBuffer::new(CaptureMode::HandsFree);
        let mut signals = vec![];
        for (index, frame) in speech.as_chunks::<FRAME_BYTES>().0.iter().enumerate() {
            if index == boundary {
                call.playback_finished();
            }
            // Prior to completion the echo canceller is available. Once the reply
            // ends, the next frame must no longer need speaker echo protection.
            let observed = call.accept_frame(frame, index < boundary)?;
            let expected = listening.accept_frame(frame, false)?;
            assert_eq!(observed.signal, expected.signal);
            assert_eq!(observed.elapsed_ms, expected.elapsed_ms);
            assert!(index < boundary || !observed.pause_playback);
            if observed.signal != SpeechSignal::None {
                signals.push(observed.signal);
            }
            if observed.signal == SpeechSignal::End {
                break;
            }
        }
        assert_eq!(signals, [SpeechSignal::Start, SpeechSignal::End]);
        assert_eq!(call.finish_wave()?, listening.finish_wave()?);
    }
    Ok(())
}

#[test]
fn keyboard_impulses_do_not_activate_capture_or_interrupt_playback() -> Result<()> {
    for mode in [CaptureMode::HandsFree, CaptureMode::BargeIn] {
        let mut capture = CaptureBuffer::new(mode);
        let mut impulse = SILENCE;
        impulse[..12].copy_from_slice(&i16::MAX.to_le_bytes().repeat(6));
        for position in 0..300 {
            let frame = if position % 5 == 0 {
                &impulse
            } else {
                &SILENCE
            };
            let observation = capture.accept_frame(frame, false)?;
            assert_eq!(observation.signal, SpeechSignal::None);
            assert!(!observation.pause_playback);
        }
        assert!(capture.finish_wave().is_err());
    }
    Ok(())
}

#[test]
fn interruption_is_reversible_until_sustained_speech_takes_over() -> Result<()> {
    for echo_controlled in [true, false] {
        let mut capture = CaptureBuffer::new(CaptureMode::BargeIn);
        let speech = utterance(1);
        let mut paused = false;
        let mut confirmed = false;
        for frame in speech.as_chunks::<FRAME_BYTES>().0 {
            let observation = capture.accept_frame(frame, echo_controlled)?;
            if observation.signal == SpeechSignal::Start {
                assert!(paused);
                assert!(!observation.pause_playback);
                confirmed = true;
                break;
            }
            paused |= observation.pause_playback;
        }
        assert!(confirmed);
    }
    Ok(())
}

#[test]
fn a_fleeting_voice_pauses_then_resumes_without_claiming_the_turn() -> Result<()> {
    let mut capture = CaptureBuffer::new(CaptureMode::BargeIn);
    let speech = utterance(1);
    let mut paused = false;
    let mut resumed = false;
    for frame in speech
        .as_chunks::<FRAME_BYTES>()
        .0
        .iter()
        .take(5)
        .chain(std::iter::repeat_n(&SILENCE, 50))
    {
        let observation = capture.accept_frame(frame, true)?;
        assert_eq!(observation.signal, SpeechSignal::None);
        assert_eq!(observation.elapsed_ms, 0);
        if observation.pause_playback {
            paused = true;
        } else if paused {
            resumed = true;
        }
    }
    assert!(paused && resumed);
    assert!(capture.finish_wave().is_err());
    Ok(())
}

#[test]
fn explicit_recording_stops_on_the_last_frame_and_waits_for_confirmation() -> Result<()> {
    let frame = 2400_i16.to_le_bytes().repeat(FRAME_BYTES / 2);
    let mut capture = CaptureBuffer::new(CaptureMode::Hold);
    for position in 1..=1_500 {
        let observation = capture.accept_frame(&frame, true)?;
        assert_eq!(observation.limit_ms, CAPTURE_LIMIT_MS);
        assert_eq!(observation.elapsed_ms, position * 20);
        assert_eq!(
            observation.signal,
            match position {
                5 => SpeechSignal::Start,
                1_500 => SpeechSignal::LimitReached,
                _ => SpeechSignal::None,
            }
        );
    }
    assert!(capture.accept_frame(&frame, true).is_err());
    let wave = capture.finish_wave()?;
    assert_eq!(wave.len(), MAX_CAPTURE_BYTES);
    assert_eq!(&wave[MAX_CAPTURE_BYTES - FRAME_BYTES..], frame);
    Ok(())
}

#[test]
fn continuous_speech_finishes_at_the_same_limit_without_losing_audio() -> Result<()> {
    let mut capture = CaptureBuffer::new(CaptureMode::HandsFree);
    let mut input = utterance(1);
    input.truncate(15 * FRAME_BYTES);
    for frame in input
        .as_chunks::<FRAME_BYTES>()
        .0
        .iter()
        .cycle()
        .take(1_500)
    {
        let observation = capture.accept_frame(frame, true)?;
        if observation.elapsed_ms == CAPTURE_LIMIT_MS {
            assert_eq!(observation.signal, SpeechSignal::LimitReached);
        }
    }
    assert_eq!(capture.finish_wave()?.len(), MAX_CAPTURE_BYTES);
    Ok(())
}

#[test]
fn silent_or_short_recordings_cannot_be_sent() -> Result<()> {
    let mut hold = CaptureBuffer::new(CaptureMode::Hold);
    assert!(hold.accept_frame(&[], true).is_err());
    for _ in 0..10 {
        hold.accept_frame(&SILENCE, true)?;
    }
    assert!(hold.finish_wave().is_err());
    let mut tap = CaptureBuffer::new(CaptureMode::Hold);
    for _ in 0..4 {
        tap.accept_frame(&3000_i16.to_le_bytes().repeat(FRAME_BYTES / 2), true)?;
    }
    assert!(tap.finish_wave().is_err());
    Ok(())
}
