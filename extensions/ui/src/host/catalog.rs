// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use proto::capability::{AgentExposure, CapabilityEffect, CapabilityGroup, CapabilitySpec};
use serde_json::json;

pub(super) const GROUP: &str = "ui";
pub(super) const CATALOG: &str = "catalog";
pub(super) const COMPOSE: &str = "compose";

pub(super) fn tools() -> CapabilityGroup {
    let catalog = CapabilitySpec::new(
        CATALOG,
        "Read the interactive answer syntax, capabilities and examples immediately without changes. Skip if you know the required components.",
        json!({"type": "object", "properties": {}, "additionalProperties": false}),
    )
    .with_effect(CapabilityEffect::read_only(Vec::new()));
    let resource = json!({
        "type": "object",
        "description": "A named file for this answer.",
        "properties": {
            "name": {
                "type": "string",
                "description": "Unique field name starting with a letter, such as sales."
            },
            "kind": {
                "type": "string",
                "enum": ["data", "image"],
                "description": "data for JSON, image for a still JPEG, PNG or WebP."
            },
            "blob_id": {
                "type": "string",
                "description": "Existing file ID including sha256: and all 64 hex digits."
            }
        },
        "required": ["name", "kind", "blob_id"],
        "additionalProperties": false
    });
    let compose = CapabilitySpec::new(
        COMPOSE,
        "Build one complete interactive answer for exploration or structured comparison. Waits for validation and temporary storage. Attach the returned presentation ID to a useful text answer. No message is sent and no displayed action runs. Use plain text for ordinary prose. See {{tool:catalog}} for syntax.",
        json!({
            "type": "object",
            "properties": {
                "layout": {
                    "type": "string",
                    "description": "One or more XML-style components with quoted attributes (49152 UTF-8 bytes total), or a sha256: file ID for that layout. Bind named values with {name}. Example: <Slider id=\"n\" label=\"Count\" min=\"1\" max=\"10\" value=\"2\"/><Metric label=\"Total\" value=\"{total}\"/><Continue message=\"Order {n} for {total}\"/>."
                },
                "program": {
                    "type": "string",
                    "description": "Optional synchronous JavaScript body (49152 UTF-8 bytes) or sha256: file ID. Reads state, event, resources and mutable memory. Return named display values, e.g. return {total:state.n*12}. No external access. Omit for static answers or simple bindings."
                },
                "resources": {
                    "type": "array",
                    "maxItems": proto::presentation::MAX_PRESENTATION_ASSETS,
                    "description": "Use only existing, authorized files, up to 32 including any program. Never inline sensitive data. Leave out unused files.",
                    "items": resource
                }
            },
            "required": ["layout"],
            "additionalProperties": false
        }),
    );
    CapabilityGroup {
        name: GROUP.into(),
        exposure: AgentExposure::Both,
        interface: proto::InterfaceContract::parse("ui@1.0").ok(),
        claim: Some("Create reusable native interactive answers such as charts, comparisons, filters, diagrams and local calculators. The reader can interact without another model call.".into()),
        instructions: Some("For interactive answers consult {{tool:catalog}} as needed, then use {{tool:compose}}. Forward the returned presentation ID unchanged alongside clear text. Text must stand alone for readers without interactive controls. To continue the conversation use <Continue message=\"...\"/>. It opens an editable draft. A LocalButton only changes the current view. Keep sensitive data in authorized file references, out of tool arguments and program text.".into()),
        entries: vec![catalog, compose],
        requires: Vec::new(),
    }
}

pub(super) const GUIDE: &str = r#"
Choose the smallest useful layout. Use XML tags, quoted attributes and escaped &amp; and &lt;. IDs start with a letter and are unique. Limit 96 components, 8 levels. Use the user's language. No styles, URLs or markup in labels.
Stack, Row, Grid, Section label="..." group children. Text and Heading contain plain text. Metric label="..." value="{key}" highlights one value. Bind {key} in text, metrics or reply messages. Show any tag conditionally with when="key" for a true flag or when="key" equals="choice".
All controls use id, label and value. Slider adds min, max and optional step. NumberInput optionally adds min and max. Toggle takes true or false. TextInput accepts short text. Select and Tabs use options="A|B|C" and value="A". LocalButton takes id and label and calls your program on a press.
Chart source="key" style="bar" or "line" shows up to 64 numbers or [{label,value}]. Use short category labels without the value, which is already displayed. Table source="key" shows records, optionally filter="query" for a text control and sort="column" for a field name. Path source="key" label="..." draws an ordered line through [x,y] pairs with coordinates 0 to 100. Image source="key" label="..." requires a named image file. Use named JSON data or a separately named program result for charts, tables and paths. Do not use control IDs as data sources. Tables show the first 40 matching records and up to 8 columns.
Continue message="Compare {choice} with the original" prepares an editable reply. CompleteTodo bot="exact-bot-id" item="2" revision="7" asks the reader to review an existing task. Only use verified IDs and revisions. No automatic writes.
Optional program: provide a JavaScript function BODY. state holds current control values. event.type is init, change or press. event.id identifies the control. Only memory survives invocations. Update it on explicit events, as init can repeat. resources contains declared JSON files by name. Return a flat object of display values (no promises, I/O or host calls). Keep computation small.
Example layout: <Slider id="qty" label="Copies" min="1" max="20" value="3"/><Metric label="Total" value="{total}"/><Chart source="costs"/><Continue message="Request {qty} copies for {total}"/>
Example program: return {total: state.qty * 12, costs: [state.qty * 12, state.qty * 9]};
For a purely local counter, use <LocalButton id="add" label="Add"/><Text>{count}</Text> and: if(event.id==="add") memory.n=(memory.n||0)+1; return {count:memory.n||0};
"#;
