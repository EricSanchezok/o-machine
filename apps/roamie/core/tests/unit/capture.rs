// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_roamie_core::{
    Result, RoamieError,
    capture::{
        CAPTURE_LIMIT_MS, CaptureMode, FRAME_BYTES, HANDS_FREE_LIMIT_MS, MicrophoneInput,
        SpeechSignal,
    },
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
        audio.len().next_multiple_of(FRAME_BYTES) + FRAME_BYTES * 100,
        0,
    );
    audio
}

#[test]
fn keeps_quiet_speech_and_its_first_syllable_after_a_long_pause() -> Result<()> {
    let capture = MicrophoneInput::new(CaptureMode::HandsFree);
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
    // The next frame belongs to the next utterance even if the worker has not
    // taken the previous one yet.
    assert_eq!(capture.accept_frame(&SILENCE, true)?.elapsed_ms, 0);
    let mut waves = capture.take_utterance()?;
    assert_eq!(waves.len(), 1);
    let recorded = waves.remove(0);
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
        let call = MicrophoneInput::new(CaptureMode::HandsFree);
        assert!(call.prepare_playback());
        call.playback_started();
        let listening = MicrophoneInput::new(CaptureMode::HandsFree);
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
        assert_eq!(call.take_utterance()?, listening.take_utterance()?);
    }
    Ok(())
}

#[test]
fn keyboard_impulses_do_not_activate_capture_or_interrupt_playback() -> Result<()> {
    for playing in [false, true] {
        let capture = MicrophoneInput::new(CaptureMode::HandsFree);
        if playing {
            assert!(capture.prepare_playback());
            capture.playback_started();
        }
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
        assert!(capture.take_utterance().is_err());
    }
    Ok(())
}

#[test]
fn interruption_is_reversible_until_sustained_speech_takes_over() -> Result<()> {
    for echo_controlled in [true, false] {
        let capture = MicrophoneInput::new(CaptureMode::HandsFree);
        assert!(capture.prepare_playback());
        capture.playback_started();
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
fn a_quiet_short_correction_survives_the_speaker_decay_window() -> Result<()> {
    let capture = MicrophoneInput::new(CaptureMode::HandsFree);
    assert!(capture.prepare_playback());
    capture.playback_started();
    // Keep 380 ms of the phrase at about -30 dB relative to the fixture.
    // The tail after the speaker pause is short but still voiced.
    let mut correction = utterance(32);
    correction[19 * FRAME_BYTES..].fill(0);
    let mut signals = Vec::new();
    for frame in correction.as_chunks::<FRAME_BYTES>().0 {
        let observation = capture.accept_frame(frame, false)?;
        if observation.signal != SpeechSignal::None {
            signals.push(observation.signal);
        }
    }
    assert_eq!(signals, [SpeechSignal::Start, SpeechSignal::End]);
    assert_eq!(capture.take_utterance()?.len(), 1);
    Ok(())
}

#[test]
fn a_short_correction_during_synthesis_needs_no_echo_guard() -> Result<()> {
    let capture = MicrophoneInput::new(CaptureMode::HandsFree);
    assert!(capture.prepare_playback());
    let mut onset = false;
    let speech = utterance(1);
    for frame in speech.as_chunks::<FRAME_BYTES>().0.iter().take(14) {
        if capture.accept_frame(frame, false)?.signal == SpeechSignal::Start {
            onset = true;
            break;
        }
    }
    assert!(onset, "a silent speaker cannot cause an echo");
    capture.playback_finished();
    capture.playback_started(); // stale output callback
    for _ in 0..100 {
        if capture.accept_frame(&SILENCE, false)?.signal == SpeechSignal::End {
            break;
        }
    }
    assert_eq!(capture.take_utterance()?.len(), 1);
    Ok(())
}

#[test]
fn tentative_frames_before_first_output_do_not_shorten_the_echo_window() -> Result<()> {
    let input = MicrophoneInput::new(CaptureMode::HandsFree);
    assert!(input.prepare_playback());
    let speech = utterance(1);
    for frame in speech.as_chunks::<FRAME_BYTES>().0 {
        if input.accept_frame(frame, false)?.pause_playback {
            break;
        }
    }
    input.playback_started();
    // The first frame with echo risk starts the decay clock, followed by
    // 200 ms of decay and 80 ms of fresh evidence.
    for frame in 1..=15 {
        let observation = input.accept_frame(&SILENCE, false)?;
        assert_eq!(observation.signal, SpeechSignal::None);
        assert_eq!(observation.pause_playback, frame < 15, "frame {frame}");
    }
    Ok(())
}

#[test]
fn without_echo_control_a_delayed_speaker_tail_cannot_claim_the_microphone() -> Result<()> {
    let speech = utterance(1);
    for delay in [0, 2, 4, 6, 8, 10] {
        let input = MicrophoneInput::new(CaptureMode::HandsFree);
        assert!(input.prepare_playback());
        input.playback_started();
        let mut paused = None;
        let mut resumed = false;
        for (i, original) in speech.as_chunks::<FRAME_BYTES>().0.iter().enumerate() {
            let frame = if paused.is_some_and(|at| i > at + delay) {
                &SILENCE
            } else {
                original
            };
            let observation = input.accept_frame(frame, false)?;
            assert_eq!(
                observation.signal,
                SpeechSignal::None,
                "tail of {delay} frames"
            );
            if observation.pause_playback {
                paused.get_or_insert(i);
            } else if paused.is_some() {
                resumed = true;
            }
        }
        assert!(resumed);
    }
    Ok(())
}

#[test]
fn a_second_syllable_during_the_echo_check_keeps_playback_paused() -> Result<()> {
    let speech = utterance(1);
    let frames = speech.as_chunks::<FRAME_BYTES>().0;
    let input = MicrophoneInput::new(CaptureMode::HandsFree);
    assert!(input.prepare_playback());
    input.playback_started();
    for frame in frames {
        if input.accept_frame(frame, false)?.pause_playback {
            break;
        }
    }
    // The speaker goes quiet. A syllable starts 60 ms into the fresh
    // listening interval, too late to qualify on its first check alone.
    for _ in 0..13 {
        let observation = input.accept_frame(&SILENCE, false)?;
        assert!(observation.pause_playback);
        assert_eq!(observation.signal, SpeechSignal::None);
    }
    let mut confirmed = false;
    for frame in frames.iter().take(3) {
        let observation = input.accept_frame(frame, false)?;
        if observation.signal == SpeechSignal::Start {
            assert!(!observation.pause_playback);
            confirmed = true;
            break;
        }
        assert!(observation.pause_playback);
    }
    assert!(confirmed, "playback resumed over a continuation");
    Ok(())
}

#[test]
fn a_fleeting_voice_pauses_then_resumes_without_claiming_the_turn() -> Result<()> {
    let capture = MicrophoneInput::new(CaptureMode::HandsFree);
    assert!(capture.prepare_playback());
    capture.playback_started();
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
    assert!(capture.take_utterance().is_err());
    Ok(())
}

#[test]
fn explicit_recording_stops_on_the_last_frame_and_waits_for_confirmation() -> Result<()> {
    let frame = 2400_i16.to_le_bytes().repeat(FRAME_BYTES / 2);
    let capture = MicrophoneInput::new(CaptureMode::Hold);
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
fn a_hesitation_does_not_split_a_correction_and_separate_turns_still_end() -> Result<()> {
    for divisor in [1, 8, 32] {
        for gap in [300, 600, 800, 900, 1_500] {
            for lead in [0, 10, 80, 190, 400] {
                let word = utterance(divisor);
                let word = &word[..NI_HAO.len() - HEADER_BYTES];
                let mut input = vec![0; lead * 32];
                input.extend_from_slice(word);
                input.resize(input.len() + gap * 32, 0);
                let second = input.len();
                input.extend_from_slice(word);
                input.resize(input.len() + 2000 * 32, 0);
                let capture = MicrophoneInput::new(CaptureMode::HandsFree);
                let mut end = None;
                for (i, frame) in input.as_chunks::<FRAME_BYTES>().0.iter().enumerate() {
                    if capture.accept_frame(frame, true)?.signal == SpeechSignal::End {
                        end = Some((i + 1) * FRAME_BYTES);
                        break;
                    }
                }
                let end = end.ok_or(o_machine_roamie_core::RoamieError::InvalidTransition)?;
                if gap == 1_500 {
                    assert!(end <= second);
                } else {
                    assert!(end >= second + word.len(), "early cutoff at {gap} ms");
                }
                assert_eq!(&capture.take_utterance()?[0][HEADER_BYTES..], &input[..end]);
            }
        }
    }
    Ok(())
}

#[test]
fn silent_or_short_recordings_cannot_be_sent() -> Result<()> {
    let hold = MicrophoneInput::new(CaptureMode::Hold);
    assert!(hold.accept_frame(&[], true).is_err());
    for _ in 0..10 {
        hold.accept_frame(&SILENCE, true)?;
    }
    assert!(hold.finish_wave().is_err());
    let tap = MicrophoneInput::new(CaptureMode::Hold);
    for _ in 0..4 {
        tap.accept_frame(&3000_i16.to_le_bytes().repeat(FRAME_BYTES / 2), true)?;
    }
    assert!(tap.finish_wave().is_err());
    Ok(())
}

#[test]
fn hands_free_never_releases_partial_speech_or_outlives_its_memory_limit() -> Result<()> {
    let input = MicrophoneInput::new(CaptureMode::HandsFree);
    let word = &NI_HAO[HEADER_BYTES..][..15 * FRAME_BYTES];
    let unfinished = MicrophoneInput::new(CaptureMode::HandsFree);
    for frame in word.as_chunks::<FRAME_BYTES>().0 {
        unfinished.accept_frame(frame, true)?;
    }
    assert!(unfinished.take_utterance().is_err());
    assert!(unfinished.finish_wave().is_err());
    let frames = (HANDS_FREE_LIMIT_MS / 20) as usize;
    for (i, frame) in word
        .as_chunks::<FRAME_BYTES>()
        .0
        .iter()
        .cycle()
        .take(frames)
        .enumerate()
    {
        let observation = input.accept_frame(frame, true)?;
        if i + 1 == frames {
            assert_eq!(observation.signal, SpeechSignal::LimitReached);
            assert_eq!(observation.elapsed_ms, HANDS_FREE_LIMIT_MS);
        } else {
            assert!(matches!(
                observation.signal,
                SpeechSignal::None | SpeechSignal::Start
            ));
        }
    }
    assert_eq!(input.take_utterance(), Err(RoamieError::AudioTooLong));
    assert_eq!(
        input.accept_frame(&SILENCE, true).err(),
        Some(RoamieError::AudioTooLong)
    );
    assert!(!input.prepare_playback());
    let discarded = MicrophoneInput::new(CaptureMode::HandsFree);
    discarded.discard();
    assert_eq!(
        discarded.accept_frame(&SILENCE, true).err(),
        Some(RoamieError::StaleOperation)
    );
    Ok(())
}

#[test]
fn short_hands_free_utterance_reserves_modestly_and_reuses_detector_in_place() -> Result<()> {
    let input = MicrophoneInput::new(CaptureMode::HandsFree);
    let speech = utterance(1);
    for _ in 0..3 {
        let mut ended = false;
        for frame in speech.as_chunks::<FRAME_BYTES>().0 {
            if input.accept_frame(frame, true)?.signal == SpeechSignal::End {
                ended = true;
                break;
            }
        }
        assert!(ended);
        let waves = input.take_utterance()?;
        assert_eq!(waves.len(), 1);
        assert!(
            waves[0].capacity() < 512 * 1024,
            "short utterance over-reserved {} bytes",
            waves[0].capacity()
        );
    }
    Ok(())
}

#[test]
fn barge_in_after_echo_check_keeps_full_endpoint_silence_budget() -> Result<()> {
    let word = &NI_HAO[HEADER_BYTES..];
    let frames = word.as_chunks::<FRAME_BYTES>().0;
    let input = MicrophoneInput::new(CaptureMode::HandsFree);
    assert!(input.prepare_playback());
    input.playback_started();
    // Pre-fill silence so prior quiet_windows climbs far above MIN_END_WINDOWS.
    for _ in 0..100 {
        assert_eq!(
            input.accept_frame(&SILENCE, false)?.signal,
            SpeechSignal::None
        );
    }
    // Trigger pause and pass through EchoDecay + EchoCheck with continuous speech.
    let mut started = false;
    for frame in frames.iter().cycle().take(40) {
        let obs = input.accept_frame(frame, false)?;
        if obs.signal == SpeechSignal::Start {
            started = true;
            break;
        }
    }
    assert!(started, "expected barge-in onset after echo check");
    input.playback_finished();
    // Pause for 800 ms (40 frames = 50 Earshot windows > 44 UNCERTAIN_END_WINDOWS,
    // < 75 MIN_END_WINDOWS). If quiet_windows leaked across start_turn(), this would
    // prematurely emit SpeechSignal::End at ~704 ms.
    for frame_index in 0..40 {
        let obs = input.accept_frame(&SILENCE, false)?;
        assert_eq!(
            obs.signal,
            SpeechSignal::None,
            "premature cutoff at {} ms after barge-in",
            (frame_index + 1) * 20
        );
    }
    // Continue speaking and then wait for natural endpoint.
    let mut ended = false;
    for frame in frames.iter().chain(std::iter::repeat_n(&SILENCE, 120)) {
        if input.accept_frame(frame, false)?.signal == SpeechSignal::End {
            ended = true;
            break;
        }
    }
    assert!(ended);
    assert_eq!(input.take_utterance()?.len(), 1);
    Ok(())
}

#[test]
fn ending_echo_risk_mid_decay_resets_tentative_state_instead_of_false_onset() -> Result<()> {
    let speech = utterance(1);
    let frames = speech.as_chunks::<FRAME_BYTES>().0;
    let input = MicrophoneInput::new(CaptureMode::HandsFree);
    assert!(input.prepare_playback());
    input.playback_started();
    // Enter EchoDecay via speaker sound.
    let mut paused = false;
    for frame in frames {
        if input.accept_frame(frame, false)?.pause_playback {
            paused = true;
            break;
        }
    }
    assert!(paused);
    // Advance into EchoCheck (14 frames total after pause trigger).
    for _ in 0..13 {
        let obs = input.accept_frame(&SILENCE, false)?;
        assert_eq!(obs.signal, SpeechSignal::None);
    }
    // Playback ends right before echo check completes -> echo_risk flips true -> false.
    input.playback_finished();
    // A single quiet/trailing frame must NOT trigger an instant false onset from leaked
    // tentative_frames >= SUSTAINED_PAUSE_FRAMES.
    let mut impulse = SILENCE;
    impulse[..12].copy_from_slice(&4000_i16.to_le_bytes().repeat(6));
    for frame in [&impulse, &SILENCE, &SILENCE] {
        let obs = input.accept_frame(frame, false)?;
        assert_eq!(obs.signal, SpeechSignal::None);
        assert!(!obs.pause_playback);
    }
    Ok(())
}

#[test]
fn provider_backlog_stops_the_call_instead_of_delivering_an_incomplete_group() -> Result<()> {
    let input = MicrophoneInput::new(CaptureMode::HandsFree);
    for i in 0..5 {
        let mut terminal = SpeechSignal::None;
        for frame in utterance(1).as_chunks::<FRAME_BYTES>().0 {
            terminal = input.accept_frame(frame, true)?.signal;
            if matches!(terminal, SpeechSignal::End | SpeechSignal::LimitReached) {
                break;
            }
        }
        assert_eq!(
            terminal,
            if i == 4 {
                SpeechSignal::LimitReached
            } else {
                SpeechSignal::End
            }
        );
        assert!(!input.prepare_playback());
    }
    assert!(input.take_utterance().is_err());
    assert!(input.accept_frame(&SILENCE, true).is_err());
    Ok(())
}
