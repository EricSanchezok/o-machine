// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{TestResult, program};
use om_ext_ui::{
    client::{Interaction, ResetState},
    contract::{self, Answer, FORMAT, ILLUSTRATION_FORMAT, Resource, ResourceKind},
};
use proto::{BlobId, Presentation};
use serde_json::{Value, json};

#[test]
fn readers_only_open_references_for_the_formats_they_advertise() {
    let id = BlobId::from_content(b"answer");
    let formats = contract::formats();
    for (format, supported) in [
        (FORMAT, true),
        (ILLUSTRATION_FORMAT, true),
        ("other", false),
    ] {
        let part = Presentation {
            version: 1,
            format: format.to_owned(),
            blob_id: id.clone(),
        }
        .into_part();
        assert_eq!(formats.contains(format), supported);
        assert_eq!(
            contract::document_id(&part).as_ref(),
            supported.then_some(&id)
        );
    }
}

#[test]
fn negotiate_the_oldest_complete_format_and_reject_disguised_drawings() -> TestResult {
    let data = Resource {
        name: "fixture".into(),
        kind: ResourceKind::Data,
    };
    for (layout, format) in [
        (r#"<Path source="fixture" label="Track"/>"#, FORMAT),
        (r#"<Chart source="fixture" style="line"/>"#, FORMAT),
        (
            r#"<Stack><Drawing source="fixture" label="Wing"/></Stack>"#,
            ILLUSTRATION_FORMAT,
        ),
        (
            r#"<Details label="Records"><Table source="fixture"/></Details>"#,
            ILLUSTRATION_FORMAT,
        ),
    ] {
        let answer = Answer::compile(layout, vec![data.clone()])?;
        let mut doc = answer.document(vec![BlobId::from_content(b"fixture")])?;
        assert_eq!(doc.format, format);
        Answer::from_document(&doc)?;
        if format == ILLUSTRATION_FORMAT {
            doc.format = FORMAT.into();
            assert!(Answer::from_document(&doc).is_err());
        }
        doc.format = "other".into();
        assert!(Answer::from_document(&doc).is_err());
    }
    Ok(())
}

const DRAWING: &str = r#"<Drawing label="Fan" source="fan"/>"#;

fn rejects(shapes: &Value) -> TestResult {
    let compiled = program(
        DRAWING,
        &format!("return {{fan:{{width:320,height:180,shapes:{shapes}}}}}"),
    )?;
    assert!(
        compiled.interact(None, None).is_err(),
        "invalid shape was accepted"
    );
    Ok(())
}

#[test]
fn geometry_is_bounded_and_never_defines_authority() -> TestResult {
    for shape in [
        json!({"type":"circle","cx":0,"cy":0,"r":3,"fill":"url(#outside)"}),
        json!({"type":"text","x":20,"y":20,"text":"ok","href":"link"}),
        json!({"type":"line","from":[0,0],"to":[3,1],"action":"send"}),
        json!({"type":"arrow","from":[0,0],"to":[5000,4]}),
        json!({"type":"curve","points":[[1,2],[2,3]]}),
        json!({"type":"rect","width":-1,"x":2,"y":4,"height":4}),
        json!({"type":"arc","cx":1,"cy":2,"r":3,"start":3,"end":"12"}),
        json!({"type":"image","source":"remote"}),
        json!({"type":"group","scale":0,"shapes":[]}),
        json!({"type":"text","text":"   ","x":0,"y":0}),
        json!({"type":"dimension","from":[0,0],"to":[1,1]}),
    ] {
        rejects(&json!([shape]))?;
    }
    let mark = json!({"type":"circle","cx":2,"cy":2,"r":2});
    rejects(&json!(vec![mark.clone(); 129]))?;
    let mut deep = mark;
    for _ in 0..5 {
        deep = json!({"type":"group","shapes":[deep]});
    }
    rejects(&json!([deep]))?;
    let path = json!({"type":"polyline","points":vec![[0,0];512]});
    rejects(&json!(vec![path; 4]))?;
    let too_many = program(
        &DRAWING.repeat(3),
        "return {fan:{width:320,height:200,shapes:Array(100).fill({type:'circle',cx:4,cy:5,r:1})}}",
    )?;
    assert!(too_many.interact(None, None).is_err());
    Ok(())
}

#[test]
fn part_selection_is_a_declared_choice_and_can_drive_a_transform() -> TestResult {
    let layout = r#"<Drawing source="fan" label="Angle" select="mode"/><Tabs id="mode" label="Direction" options="Up|Down" value="Up"/>"#;
    let source = "return {fan:{width:320,height:180,shapes:[{type:'group',translate:[100,90],rotate:state.mode==='Up'?-90:90,scale:2,label:'Up',note:'Lift',shapes:[{type:'arrow',from:[0,0],to:[20,0],color:'blue'}]}]}}";
    let answer = program(layout, source)?;
    let (initial, saved) = answer.interact(None, None)?;
    assert_eq!(initial.elements[0]["value"], "Up");
    let change = Interaction::Change {
        id: "mode".into(),
        value: json!("Down"),
    };
    let (changed, _) = answer.interact(Some(&saved), Some(&change))?;
    assert_eq!(changed.elements[0]["scene"]["shapes"][0]["rotate"], 90);
    assert_eq!(changed.reset, ResetState::Modified);
    assert!(
        program(
            &layout.replace("select=\"mode\"", "select=\"missing\""),
            source
        )
        .is_err()
    );
    let wrong_part = program(layout, &source.replace("label:'Up'", "label:'Left'"))?;
    assert!(wrong_part.interact(None, None).is_err());
    Ok(())
}

#[test]
fn initialized_memory_is_the_baseline_even_after_a_cold_open() -> TestResult {
    let open = || {
        program(
            r#"<LocalButton id="turn" label="Turn"/><Text>{angle}</Text>"#,
            "memory.angle ??= 30; if(event.type==='press') memory.angle+=15; return {angle: memory.angle};",
        )
    };
    let answer = open()?;
    let (initial, saved) = answer.interact(None, None)?;
    assert_eq!(initial.reset, ResetState::Initial);
    assert_eq!(
        open()?.interact(Some(&saved), None)?.0.reset,
        ResetState::Initial
    );
    let press = Interaction::Press { id: "turn".into() };
    let (turned, changed) = answer.interact(Some(&saved), Some(&press))?;
    assert_eq!(turned.elements[1]["text"], "45");
    assert_eq!(
        open()?.interact(Some(&changed), None)?.0.reset,
        ResetState::Modified
    );
    let (reset, _) = answer.interact(Some(&changed), Some(&Interaction::Reset))?;
    assert_eq!(reset.reset, ResetState::Initial);
    assert_eq!(reset.elements, initial.elements);
    Ok(())
}
