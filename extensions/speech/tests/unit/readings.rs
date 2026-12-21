// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

// Exercise the private sequencer without a network provider or test-only service API.
#[path = "../../src/readings.rs"]
mod sequence;

use om_ext_speech::{MAX_READING_PARTS, ReadingPart};
use sequence::ActiveReadings;

fn part(id: usize, index: usize) -> ReadingPart {
    ReadingPart {
        id: format!("{id:032x}"),
        index,
        count: 3,
    }
}

fn synthesize(
    readings: &ActiveReadings,
    actor: &str,
    id: usize,
    index: usize,
) -> Result<String, String> {
    readings
        .select_voice(actor, Some(part(id, index)), 1, 1, "Cherry")
        .and_then(sequence::VoiceSelection::complete)
        .map_err(|error| error.code)
}

#[test]
fn invalid_or_repeated_part_retires_the_reading() -> Result<(), String> {
    let readings = ActiveReadings::default();
    for index in [0, 2, 3] {
        synthesize(&readings, "phone", index, 0)?;
        assert!(synthesize(&readings, "phone", index, index).is_err());
        assert!(synthesize(&readings, "phone", index, 1).is_err());
    }
    Ok(())
}

#[test]
fn abandoning_many_readings_cannot_starve_another_client() -> Result<(), String> {
    let readings = ActiveReadings::default();
    synthesize(&readings, "desktop", 1, 0)?;
    for id in 0..64 {
        synthesize(&readings, "phone", id, 0)?;
    }
    synthesize(&readings, "tablet", 1, 0)?;
    assert!(synthesize(&readings, "phone", 0, 1).is_err());
    synthesize(&readings, "phone", 63, 1)?;
    synthesize(&readings, "desktop", 1, 1)?;
    Ok(())
}

#[test]
fn provider_failure_or_cancellation_discards_the_unfinished_reading() -> Result<(), String> {
    let readings = ActiveReadings::default();
    for index in [0, 1] {
        if index == 1 {
            synthesize(&readings, "phone", 1, 0)?;
        }
        let pending = readings
            .select_voice("phone", Some(part(1, index)), 1, 1, "Cherry")
            .map_err(|e| e.message)?;
        drop(pending);
        assert!(synthesize(&readings, "phone", 1, index + 1).is_err());
    }
    Ok(())
}

#[test]
fn overlapping_requests_cannot_revive_an_aborted_reading_or_advance_its_replacement()
-> Result<(), String> {
    let readings = ActiveReadings::default();
    let first = readings
        .select_voice("phone", Some(part(2, 0)), 1, 1, "Cherry")
        .map_err(|e| e.message)?;
    assert!(synthesize(&readings, "phone", 2, 1).is_err());
    synthesize(&readings, "phone", 2, 0)?;
    assert!(first.complete().is_err());
    synthesize(&readings, "phone", 2, 1)?;
    Ok(())
}

#[test]
fn completed_parts_keep_the_initial_voice_until_the_last_part() -> Result<(), String> {
    let readings = ActiveReadings::default();
    synthesize(&readings, "phone", 2, 0)?;
    for index in [1, 2] {
        let voice = readings
            .select_voice("phone", Some(part(2, index)), 1, 2, "Ethan")
            .and_then(sequence::VoiceSelection::complete)
            .map_err(|e| e.message)?;
        assert_eq!(voice, "Cherry");
    }
    assert!(synthesize(&readings, "phone", 2, 2).is_err());
    assert!(readings.select_voice("phone", None, 1, 2, "Ethan").is_err());
    Ok(())
}
