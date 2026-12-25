// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

// Exercise the private sequencer without a network provider or test-only service API.
#[path = "../../src/route.rs"]
mod route;
#[path = "../../src/readings.rs"]
mod sequence;

use om_ext_speech::ReadingPart;
use route::{Destination, SynthesisPlan};
use sequence::ActiveReadings;

fn plan(voice: &str) -> SynthesisPlan {
    SynthesisPlan {
        destination: Destination::DashScope,
        model: "first".into(),
        voice: voice.into(),
        speed: None,
    }
}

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
        .begin_part(actor, Some(part(id, index)), 1, 1, Ok(plan("Cherry")))
        .and_then(sequence::ReadingPartGuard::complete)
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
            .begin_part("phone", Some(part(1, index)), 1, 1, Ok(plan("Cherry")))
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
        .begin_part("phone", Some(part(2, 0)), 1, 1, Ok(plan("Cherry")))
        .map_err(|e| e.message)?;
    assert!(first.check_active().is_ok());
    assert!(synthesize(&readings, "phone", 2, 1).is_err());
    synthesize(&readings, "phone", 2, 0)?;
    assert!(first.check_active().is_err());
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
            .begin_part("phone", Some(part(2, index)), 1, 2, Ok(plan("Ethan")))
            .and_then(sequence::ReadingPartGuard::complete)
            .map_err(|e| e.message)?;
        assert_eq!(voice, "Cherry");
    }
    assert!(synthesize(&readings, "phone", 2, 2).is_err());
    assert!(
        readings
            .begin_part("phone", None, 1, 2, Ok(plan("Ethan")))
            .is_err()
    );
    Ok(())
}

#[test]
fn model_and_speed_are_pinned_but_a_changed_destination_aborts_the_reading() -> Result<(), String> {
    let readings = ActiveReadings::default();
    let endpoint = reqwest::Url::parse("http://127.0.0.1:8900/v1/").map_err(|e| e.to_string())?;
    let local = |model: &str, speed| SynthesisPlan {
        destination: Destination::OpenAiCompatible(endpoint.clone()),
        model: model.into(),
        voice: "custom".into(),
        speed: Some(speed),
    };
    readings
        .begin_part(
            "phone",
            Some(part(1, 0)),
            1,
            1,
            Ok(local("speaker-a", 1.25)),
        )
        .and_then(sequence::ReadingPartGuard::complete)
        .map_err(|e| e.message)?;
    let middle = readings
        .begin_part(
            "phone",
            Some(part(1, 1)),
            1,
            2,
            Ok(local("speaker-b", 0.75)),
        )
        .map_err(|e| e.message)?;
    assert_eq!(middle.plan.model, "speaker-a");
    assert_eq!(middle.plan.speed, Some(1.25));
    middle.complete().map_err(|e| e.message)?;
    assert!(
        readings
            .begin_part("phone", Some(part(1, 2)), 1, 3, Ok(plan("Cherry")))
            .is_err()
    );
    assert!(
        readings
            .begin_part(
                "phone",
                Some(part(1, 2)),
                1,
                4,
                Ok(local("speaker-a", 1.25))
            )
            .is_err()
    );
    Ok(())
}
