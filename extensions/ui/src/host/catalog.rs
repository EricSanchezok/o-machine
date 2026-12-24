// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use proto::capability::{AgentExposure, CapabilityEffect, CapabilityGroup, CapabilitySpec};
use serde_json::json;

pub(super) const INTERFACE: &str = "ui@1.1";
pub(super) const GROUP: &str = "ui";
pub(super) const CATALOG: &str = "catalog";
pub(super) const COMPOSE: &str = "compose";

const CLAIM: &str = concat!(
    "When an answer compares several amounts, traces a trend, explains a changing mechanism or varies an assumption, ",
    "delegate it to one subject Bot with this group and the visualization skill BEFORE answering. Easy comparisons count. ",
    "Ask for a visual and a short conclusion. Wait silently. Pass corrections to that Bot once, keeping other requirements. ",
    "Deliver ONCE with the matching presentation and 1-2 sentences together. No separate text copy. ",
    "Skip isolated facts, one-off sums or text-only requests.",
);

const INSTRUCTIONS: &str = concat!(
    "Read the visualization skill entry if available. ",
    "Use {{tool:catalog}} for syntax and {{tool:compose}} for one compact visual. ",
    "For a simple comparison use ONE chart with short labels and fixed data. ",
    "Skip extra tables, headings that repeat the conclusion and redundant metrics. ",
    "For changing inputs let the reader vary them locally. ",
    "A correction replaces the affected facts only. ",
    "Finish the revised answer. ",
    "Return its exact presentation ID and one standalone conclusion together. ",
    "Never narrate tools or copy private data into code.",
);

pub(super) fn tools() -> Result<CapabilityGroup, String> {
    let catalog = CapabilitySpec::new(
        CATALOG,
        "Look up precise layout, chart and calculation syntax before composing an answer. Immediate, read-only. Skip when familiar.",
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
        "Build a visual answer when seeing or changing something helps more than prose. Waits for syntax checks and temporary storage. No code runs and no message is sent. Forward the presentation ID with a concise standalone conclusion. See {{tool:catalog}} for syntax.",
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
                "data": {
                    "type": "object",
                    "description": "Small public example values by name, up to 16 KiB total. For a static Chart use e.g. {\"visits\":[{\"label\":\"Mon\",\"value\":12}]}, with source=\"visits\". Omit program for fixed data. Use existing files for private or large inputs."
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
    Ok(CapabilityGroup {
        name: GROUP.into(),
        exposure: AgentExposure::Bot,
        interface: Some(proto::InterfaceContract::parse(INTERFACE)?),
        claim: Some(CLAIM.into()),
        instructions: Some(INSTRUCTIONS.into()),
        entries: vec![catalog, compose],
        requires: Vec::new(),
    })
}

pub(super) const GUIDE: &str = include_str!("catalog.txt");
