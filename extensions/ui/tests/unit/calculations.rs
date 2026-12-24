// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{TestResult, program};
use om_ext_ui::client::{Interaction, ResetState};
use serde_json::json;

#[test]
fn changes_recompute_the_view_and_keep_local_memory_out_of_forwarded_copies() -> TestResult {
    let compiled = program(
        r#"
        <Slider id="qty" label="Copies" min="1" max="10" value="2"/>
        <Metric label="Total" value="{total}"/>
        <LocalButton id="pack" label="Pack"/>
        <Text>{packed} packed</Text>
        <Continue message="Order {qty} for {total}"/>
    "#,
        r#"
        if(event.id==="pack") memory.packed=state.qty;
        return {total:state.qty*12,packed:memory.packed||0};
    "#,
    )?;
    let (view, first) = compiled.interact(None, None)?;
    assert_eq!(view.elements[1]["value"], "24");
    assert_eq!(view.reset, ResetState::Initial);
    let change = Interaction::Change {
        id: "qty".into(),
        value: json!(5),
    };
    let (view, next) = compiled.interact(Some(&first), Some(&change))?;
    assert_eq!(view.elements[4]["message"], "Order 5 for 60");
    assert_eq!(view.reset, ResetState::Modified);
    let back = Interaction::Change {
        id: "qty".into(),
        value: json!(2),
    };
    assert_eq!(
        compiled.interact(Some(&next), Some(&back))?.0.reset,
        ResetState::Initial
    );
    let (_, s) = compiled.interact(Some(&next), Some(&Interaction::Press { id: "pack".into() }))?;
    let (reopened, _) = compiled.interact(Some(&s), None)?;
    assert_eq!(reopened.elements[3]["text"], "5 packed");
    assert_eq!(
        compiled.interact(None, None)?.0.elements[3]["text"],
        "0 packed"
    );
    assert_eq!(
        compiled
            .interact(Some(&s), Some(&Interaction::Reset))?
            .0
            .elements[1]["value"],
        "24"
    );
    let denied = Interaction::Change {
        id: "qty".into(),
        value: json!(99),
    };
    assert!(compiled.interact(Some(&s), Some(&denied)).is_err());
    assert_eq!(
        compiled.interact(Some(&s), None)?.0.elements[1]["value"],
        "60"
    );
    Ok(())
}

#[test]
fn real_javascript_can_build_a_curve_without_host_capabilities() -> TestResult {
    let compiled = program(
        r#"<Path label="Wave" source="curve"/><Text>{ports}</Text>"#,
        r#"
        return {curve:Array.from({length:101},(_,x)=>[x,50+30*Math.sin(x/10)]),
                ports:[typeof fetch,typeof process,typeof require,typeof window,typeof std,typeof os,typeof WebSocket].join(",")};
    "#,
    )?;
    let (view, _) = compiled.interact(None, None)?;
    assert_eq!(view.elements[0]["points"][0], json!([0, 50]));
    assert_eq!(
        view.elements[0]["points"].as_array().map(Vec::len),
        Some(101)
    );
    assert_eq!(view.elements[1]["text"], ["undefined"; 7].join(","));
    Ok(())
}

#[test]
fn a_fault_deadline_or_bad_result_only_fails_this_answer() -> TestResult {
    for body in [
        "while(true){}",
        "return {x:'a'.repeat(50000000)};",
        "throw new Error('private');",
        "return {x:'a'.repeat(135000)};",
        "return {x:{type:'CompleteTodo'}};",
        "function recurse(){return 1+recurse()}return {x:recurse()}",
        "return null;",
    ] {
        let compiled = program("<Text>{x}</Text>", body)?;
        assert!(compiled.interact(None, None).is_err());
    }
    let compiled = program("<Text>{x}</Text>", "return {x:42};")?;
    assert_eq!(compiled.interact(None, None)?.0.elements[0]["text"], "42");
    Ok(())
}

#[test]
fn only_a_synchronous_result_may_update_the_native_view() -> TestResult {
    for source in [
        "return (async () => ({answer:42}))();",
        "return import('unavailable');",
        "Promise.resolve().then(() => 1); return {};",
        "return {thenable:Promise.resolve(1).then(() => 1)};",
        "return {toJSON(){while(true){}}};",
        "return {answer:1n};",
    ] {
        let compiled = program("<Text>Test</Text>", source)?;
        assert!(compiled.interact(None, None).is_err(), "{source}");
    }
    let compiled = program("<Text>Test</Text>", "return {};")?;
    assert_eq!(compiled.interact(None, None)?.0.reset, ResetState::Hidden);
    Ok(())
}

#[test]
fn returning_to_a_decimal_step_restores_the_default_and_keeps_output_exact() -> TestResult {
    let compiled = program(
        r#"<Slider id="n" label="Price" min="0" max="1" step="0.1" value="0.3"/><Text>{n}</Text>"#,
        "return {};",
    )?;
    let edit = Interaction::Change {
        id: "n".into(),
        value: json!(0.1 + 0.2),
    };
    let (view, _) = compiled.interact(None, Some(&edit))?;
    assert_eq!(view.elements[0]["value"], json!(0.3));
    assert_eq!(view.elements[1]["text"], "0.3");
    assert_eq!(view.reset, ResetState::Initial);
    Ok(())
}
