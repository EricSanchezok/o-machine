// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Run the published examples through the same file transfers and interpreter as a reader.

use super::{Files, TestResult};
use om_ext_ui::client::{Interaction, PreparedAnswer};
use serde_json::{Value, json};
use std::sync::Arc;

async fn examples<const COUNT: usize>(document: &str) -> TestResult<[Arc<PreparedAnswer>; COUNT]> {
    let files = Files::start().await?;
    let mut answers = Vec::new();
    for block in document.split("```json\n").skip(1) {
        let (input, _) = block.split_once("\n```").ok_or("unclosed example")?;
        let answer = files.prepare(serde_json::from_str(input)?).await?;
        answer.interact(None, None)?;
        answers.push(answer);
    }
    answers
        .try_into()
        .map_err(|_| "check each guide example against its reader interactions".into())
}

fn change(id: &str, value: Value) -> Interaction {
    Interaction::Change {
        id: id.into(),
        value,
    }
}

#[tokio::test]
async fn comparisons_keep_the_primary_values_and_target() -> TestResult {
    let [bars, lines] = examples(include_str!(
        "../../skills/visualize/references/comparisons.md"
    ))
    .await?;
    let initial = bars.interact(None, None)?.0;
    assert_eq!(initial.elements[1]["points"][1]["label"], "Bus");
    let initial = lines.interact(None, None)?.0;
    assert_eq!(
        initial.elements[1]["comparison"]["others"][0]["name"],
        "Target"
    );
    assert_eq!(
        initial.elements[1]["comparison"]["others"][0]["values"][3],
        28.0
    );
    assert_eq!(initial.elements[1]["points"][3]["value"], 25.0);
    Ok(())
}

#[tokio::test]
async fn explanations_change_stages_and_keep_the_diagram_aligned() -> TestResult {
    let [stages, triangle] = examples(include_str!(
        "../../skills/visualize/references/explanations.md"
    ))
    .await?;
    let rain = stages
        .interact(None, Some(&change("stage", json!("Rain"))))?
        .0;
    assert_eq!(rain.elements.len(), 2);
    assert!(
        rain.elements[1]["text"]
            .as_str()
            .is_some_and(|s| s.contains("fall"))
    );
    let peak = triangle
        .interact(None, Some(&change("height", json!(80))))?
        .0;
    assert_eq!(peak.elements[1]["points"][1][1], 10);
    assert_eq!(peak.elements[2]["points"], json!([[50, 90], [50, 10]]));
    assert_eq!(peak.elements[3]["value"], "3200");
    Ok(())
}

#[tokio::test]
async fn local_controls_cover_ties_and_repeated_actions() -> TestResult {
    let [rates, packing] = examples(include_str!(
        "../../skills/visualize/references/interaction.md"
    ))
    .await?;
    for (days, winner) in [(1, "Daily"), (5, "Same price"), (6, "Membership")] {
        let view = rates.interact(None, Some(&change("days", json!(days))))?.0;
        assert_eq!(view.elements[0]["value"], winner);
    }
    let mut choices = None;
    for _ in 0..4 {
        let press = Interaction::Press { id: "pack".into() };
        let (_, next) = packing.interact(choices.as_ref(), Some(&press))?;
        choices = Some(next);
    }
    let completed = packing.interact(choices.as_ref(), None)?.0;
    assert_eq!(completed.elements[0]["value"], "0");
    assert_eq!(completed.elements[1]["type"], "Text");
    Ok(())
}

#[tokio::test]
async fn scenarios_recompute_the_deadline_and_filter_records() -> TestResult {
    let [studio, classes] = examples(include_str!(
        "../../skills/visualize/references/scenarios.md"
    ))
    .await?;
    for (minutes, finish) in [
        (25, "5 min spare"),
        (40, "Just on time"),
        (45, "5 min over"),
    ] {
        let view = studio
            .interact(None, Some(&change("lights", json!(minutes))))?
            .0;
        assert_eq!(view.elements[0]["text"], finish);
        let curve = &view.elements[4]["children"][0];
        assert_eq!(curve["selected_index"], minutes / 5 - 1);
        assert_eq!(curve["comparison"]["others"][0]["values"][0], 60.0);
    }
    let class_list = classes
        .interact(None, Some(&change("search", json!("Gla"))))?
        .0;
    assert_eq!(class_list.elements[1]["rows"], json!([["Glazing", "45"]]));
    Ok(())
}

#[tokio::test]
async fn illustrations_link_a_moving_part_and_a_choice_to_the_explanation() -> TestResult {
    let [reel, routes] =
        examples(include_str!("../../skills/visualize/references/drawing.md")).await?;
    for (angle, length) in [(0, "0.0 cm"), (90, "15.7 cm"), (360, "62.8 cm")] {
        let view = reel.interact(None, Some(&change("angle", json!(angle))))?.0;
        let shapes = &view.elements[1]["scene"]["shapes"];
        assert_eq!(shapes[2]["rotate"], angle);
        assert_eq!(shapes[8]["text"], length);
        assert_eq!(view.elements[3]["type"], "Details");
    }
    let bypass = routes
        .interact(None, Some(&change("path", json!("Lower"))))?
        .0;
    assert_eq!(bypass.elements[0]["value"], "Lower");
    assert!(
        bypass.elements[2]["text"]
            .as_str()
            .is_some_and(|text| text.contains("bypasses"))
    );
    Ok(())
}
