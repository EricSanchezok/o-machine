// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use proto::capability::{AgentExposure, CapabilityEffect, CapabilityGroup, CapabilitySpec};
use serde_json::json;

pub(super) const UI_INTERFACE: &str = "ui@1.2";
pub(super) const UI_GROUP: &str = "ui";
pub(super) const UI_CATALOG: &str = "catalog";
pub(super) const UI_COMPOSE: &str = "compose";

const CLAIM: &str = concat!(
    "For comparisons, trends, choices, shapes, motion or mechanisms, ",
    "delegate to ONE subject Bot with this group and the visualize skill. Simple cases count. ",
    "Ask for ONE figure. Wait silently. Forward corrections once to that Bot. Keep other constraints. ",
    "Deliver ONCE with the matching presentation and 1–2 plain sentences. Never invent currency, units or periods. For trends use only observed points. Use plain math, no LaTeX. ",
    "Skip isolated facts, one-off sums and text-only requests.",
);

const INSTRUCTIONS: &str = concat!(
    "Read the visualize skill if available. Check {{tool:catalog}} for syntax and use {{tool:compose}} once ready. ",
    "Choose ONE focal figure. For mechanisms and spatial questions draw the actual parts with Drawing, labels and arrows. ",
    "Link positions to the cause. No second plot in the drawing. For trends or prices use Chart style=line, for categories use Chart style=bar. Never draw axes by hand. ",
    "Show one result, the margin and only controls that matter. Use plain math symbols. No LaTeX, repeated numbers, extra charts, tables or gesture instructions. ",
    "Name each series. Never invent currency, units or time periods. For measured trends, plot only recorded observations and report the first observed lead. Skip interpolated crossings. ",
    "Apply corrections to the same task. Give the exact presentation ID with a brief conclusion. Qualify changing values by their input. ",
    "Never narrate tools or copy private data into code.",
);

pub(super) fn capability_group() -> Result<CapabilityGroup, String> {
    let catalog = CapabilitySpec::new(
        UI_CATALOG,
        "Look up drawing shapes, layout, chart and calculation syntax before composing an answer. Immediate, read-only. Check before drawing.",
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
                "description": "data for JSON up to 512 KiB. image for a still JPEG, PNG, WebP, BMP, HEIC, HEIF or AVIF up to 2 MiB."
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
        UI_COMPOSE,
        "Build a visual answer when seeing or changing something helps more than prose. Waits for syntax checks and temporary storage. No code runs and no message is sent. Forward the presentation ID with a concise standalone conclusion. See {{tool:catalog}} for syntax.",
        json!({
            "type": "object",
            "properties": {
                "layout": {
                    "type": "string",
                    "description": "One or more XML-style components with quoted attributes (49152 UTF-8 bytes total), or a sha256: file ID for that layout. Bind named values with {name}. Example: <Metric label=\"Total\" value=\"{total}\"/><Slider id=\"n\" label=\"Count\" min=\"1\" max=\"10\" value=\"2\"/>. Use Drawing for diagrams."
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
        name: UI_GROUP.into(),
        exposure: AgentExposure::Bot,
        interface: Some(proto::InterfaceContract::parse(UI_INTERFACE)?),
        claim: Some(CLAIM.into()),
        instructions: Some(INSTRUCTIONS.into()),
        entries: vec![catalog, compose],
        requires: Vec::new(),
    })
}

pub(super) const CATALOG_TEXT: &str = include_str!("catalog.txt");
