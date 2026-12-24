// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Validate resource ordering, authoring diagnostics and data projection.

use super::{Files, TestResult};
use om_ext_ui::{
    client::{AnswerSession, Interaction},
    host::compose,
};
use serde_json::{Value, json};

#[tokio::test]
async fn small_inputs_use_ordinary_assets_in_manifest_order() -> TestResult {
    let files = Files::start().await?;
    let fee = files.put("application/json", "3").await;
    let args = json!({
        "layout":"<Metric label=\"Total\" value=\"{sum}\"/>",
        "resources":[{"name":"fee","kind":"data","blob_id":fee}],
        "data":{"costs":[2,5]},
        "program":"return {sum: resources.costs.reduce((a,b)=>a+b,resources.fee)}"
    });
    let reference = compose(&files.client, args).await?;
    let doc = files
        .client
        .blobs()
        .download_presentation(&reference)
        .await?;
    assert_eq!(doc.assets.len(), 3);
    assert_eq!(doc.assets[0], fee);
    assert_eq!(doc.assets[1], proto::BlobId::from_content(b"[2,5]"));
    assert_eq!(doc.content["resources"][2]["kind"], "program");
    let answer = AnswerSession::default()
        .load(&files.client, reference.blob_id)
        .await?;
    assert_eq!(answer.interact(None, None)?.0.elements[0]["value"], "10");
    Ok(())
}

#[tokio::test]
async fn invalid_fixed_figures_fail_before_upload() -> TestResult {
    let files = Files::start().await?;
    for data in [
        json!({"v":[1,"missing"]}),
        json!({"v":[1],"other":[1]}),
        json!({"v":[0],"large":"z".repeat(16*1024)}),
        json!({"v":[{"value":1, "series":"X", "compare":{"Y":2}},{"value":3}]}),
        json!({"v":[{"value":1, "series":"X", "compare":{"X":2}}]}),
        json!({"v":[{"value":1, "series":"X", "compare":{"Y":2,"Z":3,"Q":4}}]}),
    ] {
        let result = compose(
            &files.client,
            json!({"layout":"<Chart source=\"v\"/>","data":data}),
        )
        .await;
        assert!(result.is_err());
    }
    assert!(files.store.lock().await.is_empty());
    Ok(())
}

#[tokio::test]
async fn hidden_inline_drawings_are_checked_even_with_a_calculation() -> TestResult {
    let files = Files::start().await?;
    for (layout, program) in [
        (
            r#"<Toggle id="show" label="Show" value="false"/><Drawing label="Hub" source="hub" when="show"/>"#,
            None,
        ),
        (
            r#"<Text>{angle}</Text><Drawing source="hub" label="Hub"/>"#,
            Some("return {angle:15}"),
        ),
    ] {
        let result = compose(
            &files.client,
            json!({
                "layout": layout,
                "program": program,
                "data": { "hub": { "width": 320, "height": 180, "shapes": [
                    {"type":"polygon","points":[[10,10],[40,30],[60,10]],"arrow":true}
                ] } }
            }),
        )
        .await;
        assert!(result.is_err_and(|e| e.to_string().contains("unsupported drawing fields")));
    }
    assert!(files.store.lock().await.is_empty());
    Ok(())
}

#[tokio::test]
async fn filters_and_preview_limits_do_not_hide_invalid_table_records() -> TestResult {
    let files = Files::start().await?;
    let layout = r#"<TextInput id="q" label="Find" value="Blue"/><Table source="v" filter="q" sort="Count"/>"#;
    for last in [
        json!({"Name":"Red","Extra":2}),
        json!({"Name":"Red","Count":[]}),
        json!({"Name":"x".repeat(513),"Count":2}),
    ] {
        let mut records = vec![json!({"Name":"Blue","Count":1}); 40];
        records.push(last);
        assert!(
            compose(&files.client, json!({"layout":layout,"data":{"v":records}}))
                .await
                .is_err()
        );
    }
    assert!(
        compose(
            &files.client,
            json!({"layout":layout,"data":{"v":[{"Name":"Blue"}]}})
        )
        .await
        .is_err()
    );
    assert!(files.store.lock().await.is_empty());
    Ok(())
}

#[tokio::test]
async fn program_errors_locate_the_body_without_repeating_source() -> TestResult {
    let files = Files::start().await?;
    for (source, detail) in [
        ("const name='private';\nlet n=;", "line 2"),
        ("return {x:/private/.test('abc')};", "Regular expressions"),
        ("const state='private';", "redeclare"),
    ] {
        let args = json!({"layout":"<Text>Hello</Text>","program":source});
        let error = compose(&files.client, args)
            .await
            .err()
            .ok_or("expected invalid calculation")?
            .to_string();
        assert!(error.contains(detail), "{error}");
        assert!(!error.contains("private"));
    }
    assert!(files.store.lock().await.is_empty());
    Ok(())
}

#[tokio::test]
async fn positions_and_a_single_cursor_stay_in_step_with_the_control() -> TestResult {
    let files = Files::start().await?;
    let invalid = [
        json!([{"value":2, "x":4}, {"value":7, "x":4}]),
        json!([{"value":2}, {"value":7, "x":5}]),
        json!([{"value":2, "selected":true}, {"value":7, "selected":true}]),
        json!([{"value":2, "selected":"true"}]),
        json!([{"value":2}, {"value":7, "compare":{"Other":5}}]),
    ];
    for rows in invalid {
        assert!(
            compose(
                &files.client,
                json!({
                    "layout":r#"<Chart source="prices" style="line"/>"#,
                    "data":{"prices": rows}
                })
            )
            .await
            .is_err()
        );
    }
    assert!(files.store.lock().await.is_empty());
    let answer = files.prepare(json!({
        "layout":r#"<Slider id="n" label="Hours" min="1" max="9" value="2"/><Chart source="prices" style="line"/>"#,
        "program": "return {prices:[1,2,6,9].map(x=>({x,label:String(x),value:x*5,compare:{Plan:20},selected:x===state.n}))};"
    })).await?;
    let (view, initial) = answer.interact(None, None)?;
    let chart = &view.elements[1];
    assert_eq!(chart["positions"], json!([1.0, 2.0, 6.0, 9.0]));
    assert_eq!(chart["selected_index"], 1);
    assert_eq!(chart["comparison"]["primary"], Value::Null);
    assert_eq!(chart["comparison"]["others"][0]["name"], "Plan");
    let pick = |n| Interaction::Change {
        id: "n".into(),
        value: json!(n),
    };
    let (between, choices) = answer.interact(Some(&initial), Some(&pick(4)))?;
    assert!(between.elements[1].get("selected_index").is_none());
    let end = answer.interact(Some(&choices), Some(&pick(9)))?.0;
    assert_eq!(end.elements[1]["selected_index"], 3);
    Ok(())
}

#[tokio::test]
async fn separate_series_never_become_one_continuous_curve() -> TestResult {
    let files = Files::start().await?;
    let layout = r#"<Chart style="line" source="rates"/>"#;
    let grouped = json!([
        {"label":"Mon","series":"A","value":7,"x":1},
        {"label":"Thu","series":"A","value":9,"x":4},
        {"label":"Mon","series":"B","value":2,"x":1},
        {"label":"Thu","series":"B","value":3,"x":4,"selected":true},
        {"label":"Mon","series":"C","value":4,"x":1},
        {"label":"Thu","series":"C","value":6,"x":4,"selected":true}
    ]);
    let paired = json!([
        {"label":"Mon","series":"A","value":7,"x":1,"compare":{"B":2,"C":4}},
        {"label":"Thu","series":"A","value":9,"x":4,"compare":{"C":6,"B":3},"selected":true}
    ]);
    let mut views = Vec::new();
    for rates in [&grouped, &paired] {
        let answer = files
            .prepare(json!({"layout":layout,"data":{"rates":rates}}))
            .await?;
        let view = answer.interact(None, None)?.0;
        let chart = &view.elements[0];
        assert_eq!(chart["points"].as_array().map(Vec::len), Some(2));
        assert_eq!(
            chart["comparison"]["others"],
            json!([
                {"name":"B","values":[2.0,3.0]}, {"name":"C","values":[4.0,6.0]}
            ])
        );
        assert_eq!(chart["selected_index"], 1);
        views.push(view.elements);
    }
    assert_eq!(views[0], views[1]);
    for (key, bad) in [
        ("label", json!("Fri")),
        ("x", json!(3)),
        ("series", json!("D")),
    ] {
        let mut misaligned = grouped.clone();
        misaligned[3][key] = bad;
        assert!(
            compose(
                &files.client,
                json!({"layout":layout,"data":{"rates":misaligned}})
            )
            .await
            .is_err()
        );
    }
    Ok(())
}

#[tokio::test]
async fn bars_follow_selection_and_bad_annotations_leave_other_axes_intact() -> TestResult {
    let files = Files::start().await?;
    let answer = files.prepare(json!({
        "layout":r#"<Slider id="n" label="Seats" min="1" max="10" value="8"/><Chart source="fares"/><Chart source="timeline" style="line"/>"#,
        "program": "return {fares:Array.from({length:10},(_,i)=>({value:i*8,selected:i+1===state.n})), timeline:[1,4,10].map(x=>({x,value:x,selected:x!==4}))};"
    })).await?;
    let (view, initial) = answer.interact(None, None)?;
    assert_eq!(view.elements[1]["selected_index"], 7);
    assert_eq!(view.elements[2]["positions"], json!([1.0, 4.0, 10.0]));
    assert!(view.elements[2].get("selected_index").is_none());
    let change = Interaction::Change {
        id: "n".into(),
        value: json!(10),
    };
    let next = answer.interact(Some(&initial), Some(&change))?.0;
    assert_eq!(next.elements[1]["selected_index"], 9);
    Ok(())
}
