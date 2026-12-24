// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Read unlabelled, frame-aligned 16 kHz mono PCM16LE from stdin.
//! Keep all reference times and even recording lengths outside the detector.

use o_machine_roamie_core::capture::{CaptureMode, FRAME_BYTES, MicrophoneInput, SpeechSignal};
use std::io::{self, BufRead, Read, Write};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut input = io::stdin().lock();
    let mut arguments = std::env::args().skip(1);
    let emit_waves = match arguments.next().as_deref() {
        None => false,
        Some("--emit-waves") => true,
        Some("--interrupt") => return interruption(input, arguments.next().as_deref()),
        Some(_) => return Err("unknown replay mode".into()),
    };
    let capture = MicrophoneInput::new(CaptureMode::HandsFree);
    let mut frame = [0; FRAME_BYTES];
    let mut clock = 0_u64;
    let mut start = None;
    while !input.fill_buf()?.is_empty() {
        input.read_exact(&mut frame)?;
        clock += 20;
        let observed = capture.accept_frame(&frame, true)?;
        match observed.signal {
            SpeechSignal::None => {}
            SpeechSignal::Start => start = Some(clock),
            SpeechSignal::End | SpeechSignal::LimitReached => {
                let outcome = if observed.signal == SpeechSignal::End {
                    "end"
                } else {
                    "limit"
                };
                println!(
                    "{outcome} {} {clock} {}",
                    start.unwrap_or_default(),
                    observed.elapsed_ms
                );
                if observed.signal == SpeechSignal::End {
                    let waves = capture.take_utterance()?;
                    if emit_waves {
                        // Opt-in local ASR diagnostics read concatenated RIFF records
                        // from the pipe. Never write sound or labels into reports.
                        let mut output = io::stdout().lock();
                        for wave in waves {
                            output.write_all(&wave)?;
                        }
                    }
                }
                return Ok(());
            }
        }
    }
    // Exhausting the sample budget is a miss, never an endpoint.
    println!("timeout {} {clock} 0", start.unwrap_or_default());
    Ok(())
}

/// Model a speaker that stops after a bounded tail. Without a tail argument
/// keep the original microphone signal, even after a tentative pause.
fn interruption(
    mut input: impl BufRead,
    tail_ms: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    let tail = tail_ms.map(str::parse::<u64>).transpose()?;
    let capture = MicrophoneInput::new(CaptureMode::HandsFree);
    if !capture.prepare_playback() {
        return Err("unable to start playback".into());
    }
    capture.playback_started();
    let mut paused = None;
    let mut clock = 0_u64;
    let mut frame = [0; FRAME_BYTES];
    while !input.fill_buf()?.is_empty() {
        input.read_exact(&mut frame)?;
        clock += 20;
        if let (Some(at), Some(wait)) = (paused, tail)
            && clock - at > wait
        {
            frame.fill(0);
        }
        let observed = capture.accept_frame(&frame, false)?;
        if observed.pause_playback {
            paused.get_or_insert(clock);
        }
        if observed.signal == SpeechSignal::Start {
            println!("{} {clock}", paused.unwrap_or_default());
            return Ok(());
        }
    }
    println!("{} 0", paused.unwrap_or_default());
    Ok(())
}
