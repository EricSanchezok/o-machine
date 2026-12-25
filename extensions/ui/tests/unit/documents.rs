// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::TestResult;
use om_ext_ui::{
    client::{AnswerRequest, Interaction, PreparedAnswer},
    contract::{Answer, Resource, ResourceKind},
};
use proto::BlobId;
use serde_json::json;

#[test]
fn untrusted_layouts_fail_before_controls_exist() {
    for input in [
        "<Script/>",
        "<Text>{missing}</Text>",
        "<Text>{2 + 3}</Text>",
        "<Text when=\"missing\">Hi</Text>",
        "<Text>{open</Text>",
        "<Text onclick=\"jump\">text</Text>",
        "<Text>ok<Stack/></Text>",
        "<Image source=\"https://example.org\" label=\"photo\"/>",
        "<Stack/>",
        "<LocalButton id=\"foo\" label=\"Run\"/>",
        "<NumberInput id=\"x\" label=\"N\" value=\"2\"/><Toggle id=\"x\" label=\"N\"/>",
        "<Slider id=\"x\" label=\"N\" value=\"1\" min=\"0\" max=\"5\" step=\"0\"/>",
        "<CompleteTodo bot=\"x\" item=\"1\" revision=\"0\"/>",
        "<Continue message=\"ok\" tool=\"delete\"/>",
        "<!DOCTYPE a><Text>hi</Text>",
    ] {
        assert!(Answer::compile(input, vec![]).is_err(), "{input}");
    }
    let nested = format!(
        "{}<Text>deep</Text>{}",
        "<Stack>".repeat(8),
        "</Stack>".repeat(8)
    );
    assert!(Answer::compile(&nested, vec![]).is_err());
    assert!(Answer::compile(&"<Text>many</Text>".repeat(97), vec![]).is_err());
}

#[test]
fn built_in_filter_sort_and_visibility_work_without_a_script() -> TestResult {
    let layout = r#"
        <Heading>Trip</Heading>
        <TextInput id="search" label="Find"/>
        <Table source="places" sort="cost" filter="search"/>
        <Toggle id="details" label="Details"/>
        <Section when="details" label="Details"><Text>Filter: {search}</Text></Section>
    "#;
    let data = br#"[{"city":"York","cost":20},{"city":"Bath","cost":4}]"#.to_vec();
    let doc = Answer::compile(
        layout,
        vec![Resource {
            name: "places".into(),
            kind: ResourceKind::Data,
        }],
    )?
    .document(vec![BlobId::from_content(&data)])?;
    assert!(PreparedAnswer::from_bytes(&doc, vec![b"[]".to_vec()]).is_err());
    let compiled = PreparedAnswer::from_bytes(&doc, vec![data])?;
    let (view, initial) = compiled.interact(None, None)?;
    assert_eq!(view.elements.len(), 4);
    assert_eq!(view.elements[2]["rows"][0][0], "Bath");
    let filter = Interaction::Change {
        id: "search".into(),
        value: json!("YORK"),
    };
    let (view, next) = compiled.interact(Some(&initial), Some(&filter))?;
    assert_eq!(view.elements[2]["rows"], json!([["York", "20"]]));
    let toggle = Interaction::Change {
        id: "details".into(),
        value: json!(true),
    };
    let (view, _) = compiled.interact(Some(&next), Some(&toggle))?;
    assert_eq!(view.elements[4]["children"][0]["text"], "Filter: YORK");
    Ok(())
}

#[test]
fn a_forged_document_cannot_skip_the_composer_checks() -> TestResult {
    let mut doc = Answer::compile("<Text>ok</Text>", vec![])?.document(Vec::new())?;
    doc.content["elements"][0]["widget"]["type"] = json!("WebView");
    assert!(Answer::from_document(&doc).is_err());
    doc.content["elements"][0]["widget"] =
        json!({"type":"LocalButton","id":"noProgram","label":"go"});
    assert!(Answer::from_document(&doc).is_err());
    Ok(())
}

#[test]
fn private_choices_follow_an_occurrence_not_its_content_hash() -> TestResult {
    let mut request = AnswerRequest {
        document_id: BlobId::from_content(b"same"),
        thread: "main".into(),
        event_id: "1".into(),
        revision: None,
        interaction: None,
    };
    let first = request.occurrence()?;
    request.thread = "bot:1".into();
    assert_ne!(request.occurrence()?, first);
    request.thread = "main".into();
    request.event_id = "2".into();
    assert_ne!(request.occurrence()?, first);
    Ok(())
}

#[test]
fn figures_require_a_data_resource_or_a_distinct_program_result() {
    let resources = || {
        vec![
            Resource {
                name: "cover".into(),
                kind: ResourceKind::Image,
            },
            Resource {
                name: "program".into(),
                kind: ResourceKind::Program,
            },
        ]
    };
    for layout in [
        r#"<Table source="cover"/>"#,
        r#"<Chart source="program"/>"#,
        r#"<Path label="Wave" source="scale"/><NumberInput id="scale" label="Scale" value="1"/>"#,
        r#"<LocalButton id="run" label="Run"/><Chart source="run"/>"#,
        r#"<Table source="cities" filter="cover"/>"#,
    ] {
        assert!(Answer::compile(layout, resources()).is_err(), "{layout}");
    }
    assert!(Answer::compile(r#"<Chart source="computed"/>"#, resources()).is_ok());
}

#[test]
fn image_previews_are_bounded_verified_and_transferred_once() -> TestResult {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use image::{DynamicImage, ImageFormat};
    use std::io::Cursor;

    let mut png = Cursor::new(Vec::new());
    DynamicImage::new_rgba8(1280, 100).write_to(&mut png, ImageFormat::Png)?;
    let bytes = png.into_inner();
    let data = b"42".to_vec();
    let answer = Answer::compile(
        r#"<Image source="cover" label="Lake"/><Text>{cost}</Text><Toggle id="book" label="Book"/>"#,
        vec![
            Resource {
                name: "cover".into(),
                kind: ResourceKind::Image,
            },
            Resource {
                name: "cost".into(),
                kind: ResourceKind::Data,
            },
        ],
    )?;
    let document = answer.document(vec![
        BlobId::from_content(&bytes),
        BlobId::from_content(&data),
    ])?;
    assert!(PreparedAnswer::from_bytes(&document, vec![bytes.clone()]).is_err());
    assert!(PreparedAnswer::from_bytes(&document, vec![data.clone(), bytes.clone()]).is_err());
    let fake_image = b"<svg/>".to_vec();
    let fake = answer.document(vec![
        BlobId::from_content(&fake_image),
        BlobId::from_content(&data),
    ])?;
    assert!(PreparedAnswer::from_bytes(&fake, vec![fake_image, data.clone()]).is_err());

    let compiled = PreparedAnswer::from_bytes(&document, vec![bytes, data])?;
    let (view, saved) = compiled.interact(None, None)?;
    let preview = view.images["cover"]
        .strip_prefix("data:image/png;base64,")
        .ok_or("bad preview")?;
    let decoded = image::load_from_memory(&STANDARD.decode(preview)?)?;
    assert_eq!((decoded.width(), decoded.height()), (640, 50));
    let book = Interaction::Change {
        id: "book".into(),
        value: json!(true),
    };
    let (changed, _) = compiled.interact(Some(&saved), Some(&book))?;
    assert!(changed.images.is_empty());
    assert_eq!(changed.elements[0]["source"], "cover");
    Ok(())
}

#[test]
fn authoring_diagnostics_locate_errors_without_quoting_values() -> TestResult {
    for (layout, context) in [
        (r#"<Metric label="{total}" value="7"/>"#, "fixed label"),
        (
            r#"<Slider label="N" id="count" min="0" max="10" value="confidential"/>"#,
            "finite numbers",
        ),
        (
            r#"<Grid columns="confidential"><Text>x</Text></Grid>"#,
            "columns",
        ),
        ("<Section><Text>x</Text></Section>", "label"),
        (
            r#"<Chart style="confidential" source="counts"/>"#,
            "bar or line",
        ),
        ("<WidgetWithNoDefinition/>", "component name"),
    ] {
        let source = format!("<Text>ok</Text>\n  {layout}");
        let error = Answer::compile(&source, vec![])
            .err()
            .ok_or("expected an error")?
            .to_string();
        assert!(
            error.contains(context) && error.contains("line 2, column 3"),
            "{error}"
        );
        assert!(!error.contains("confidential"));
    }
    let invalid = r#"<Slider id="count" label="N" min="1" step="2" max="5" value="2"/>"#;
    let hint = Answer::compile(invalid, vec![])
        .err()
        .ok_or("expected a step error")?
        .to_string();
    assert!(hint.contains("count") && hint.contains("step"));
    Ok(())
}

#[test]
fn a_legacy_chart_still_displays_its_primary_values_despite_other_record_columns() -> TestResult {
    let data = br#"[{"label":"Day","value":4,"series":null,"compare":{"a":true},"x":"west","selected":1}]"#.to_vec();
    let doc = Answer::compile(
        r#"<Chart source="readings" style="line"/>"#,
        vec![Resource {
            name: "readings".into(),
            kind: ResourceKind::Data,
        }],
    )?
    .document(vec![BlobId::from_content(&data)])?;
    let prepared = PreparedAnswer::from_bytes(&doc, vec![data])?;
    let view = prepared.interact(None, None)?.0;
    let chart = &view.elements[0];
    assert_eq!(chart["points"], json!([{"label":"Day","value":4.0}]));
    for field in ["comparison", "positions", "selected_index"] {
        assert!(chart.get(field).is_none());
    }
    Ok(())
}

#[test]
fn unrelated_legacy_series_remain_readable_without_a_false_connection() -> TestResult {
    let data =
        br#"[{"label":"Jan","value":8,"series":"A"},{"label":"Feb","value":2,"series":"B"}]"#
            .to_vec();
    let doc = Answer::compile(
        r#"<Chart source="readings" style="line"/>"#,
        vec![Resource {
            name: "readings".into(),
            kind: ResourceKind::Data,
        }],
    )?
    .document(vec![BlobId::from_content(&data)])?;
    let prepared = PreparedAnswer::from_bytes(&doc, vec![data])?;
    let view = prepared.interact(None, None)?.0;
    let chart = &view.elements[0];
    assert_eq!(chart["style"], "bar");
    assert_eq!(
        chart["points"],
        json!([{"label":"Jan","value":8.0},{"label":"Feb","value":2.0}])
    );
    Ok(())
}
