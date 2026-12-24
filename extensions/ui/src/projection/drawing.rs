// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Validate geometry before it crosses the native bridge. Walk borrowed JSON
//! with an explicit depth budget, including data returned by a local program.

use crate::contract::{Answer, AnswerError, AnswerResult, invalid};
use serde_json::Value;
use std::collections::BTreeSet;

const COLORS: &[&str] = &[
    "ink", "muted", "paper", "blue", "teal", "green", "gold", "orange", "red", "violet", "none",
];
const SHARED: &[&str] = &["type", "label", "note"];
const PAINT: &[&str] = &["color", "fill", "opacity", "strokeWidth", "dashed"];
const CANVAS_HINT: &str = "Use a Drawing source with width, height and a nonempty shapes array. Try 320 by 190. Keep each side within 64–1024 and width/height within 0.5–4.";
const BUDGET_HINT: &str = "Simplify the drawing. Use at most 128 shapes, 1536 points, four nested groups and 24 labeled parts per figure.";
const POINT_HINT: &str =
    "Use numeric [x,y] pairs within ±4096. A curve needs three or four points, including its ends.";

/// Limit total native display work even if a layout repeats the same source.
#[derive(Default)]
pub(super) struct DrawingBudget {
    shapes: usize,
    points: usize,
}

impl DrawingBudget {
    pub(super) fn check(
        &mut self,
        scene: &Value,
        answer: &Answer,
        select: Option<&str>,
    ) -> AnswerResult<()> {
        check_keys(scene, &[&["width", "height", "shapes"]])?;
        let width = number(&scene["width"], 64.0, 1024.0, CANVAS_HINT)?;
        let height = number(&scene["height"], 64.0, 1024.0, CANVAS_HINT)?;
        if !(0.5..=4.0).contains(&(width / height)) {
            return Err(invalid(CANVAS_HINT));
        }
        let mut figure = Figure::default();
        figure.visit(&scene["shapes"], 0, 1.0)?;
        if let Some(key) = select {
            let options = answer.choice_options(key).ok_or(AnswerError::Computation)?;
            if figure.labels.is_empty()
                || figure
                    .labels
                    .iter()
                    .any(|name| !options.iter().any(|item| item == name))
            {
                return Err(invalid(
                    "Give selectable parts labels matching options of the linked Tabs or Select.",
                ));
            }
        }
        self.shapes += figure.shapes;
        self.points += figure.points;
        if self.shapes > 256 || self.points > 3072 {
            return Err(invalid(
                "Keep all visible drawings together within 256 shapes and 3072 points.",
            ));
        }
        Ok(())
    }
}

#[derive(Default)]
struct Figure<'a> {
    shapes: usize,
    points: usize,
    labels: BTreeSet<&'a str>,
}

impl<'a> Figure<'a> {
    fn visit(&mut self, value: &'a Value, depth: usize, scale: f64) -> AnswerResult<()> {
        let shapes = value
            .as_array()
            .filter(|items| !items.is_empty())
            .ok_or_else(|| invalid(CANVAS_HINT))?;
        self.shapes += shapes.len();
        if depth > 4 || self.shapes > 128 {
            return Err(invalid(BUDGET_HINT));
        }
        for (index, shape) in shapes.iter().enumerate() {
            self.shape(shape, depth, scale).map_err(|error| {
                AnswerError::Invalid(format!("Drawing part {}. {error}", index + 1))
            })?;
        }
        Ok(())
    }

    fn shape(&mut self, shape: &'a Value, depth: usize, scale: f64) -> AnswerResult<()> {
        if let Some(label) = shape.get("label") {
            self.labels.insert(caption(label, 128)?);
            if self.labels.len() > 24 {
                return Err(invalid(BUDGET_HINT));
            }
        }
        if let Some(note) = shape.get("note") {
            if shape.get("label").is_none() {
                return Err(invalid("Add a short part label for this note."));
            }
            caption(note, 512)?;
        }
        let kind = shape["type"].as_str().unwrap_or_default();
        if kind == "group" {
            check_keys(
                shape,
                &[&["shapes", "translate", "rotate", "scale"], SHARED],
            )?;
            if let Some(offset) = shape.get("translate") {
                point(offset)?;
            }
            if let Some(angle) = shape.get("rotate") {
                coordinate(angle)?;
            }
            let scale = scale * optional_number(shape, "scale", 0.05, 16.0, 1.0)?;
            if !(0.05..=16.0).contains(&scale) {
                return Err(invalid("Keep the combined group scale within 0.05–16."));
            }
            return self.visit(&shape["shapes"], depth + 1, scale);
        }
        if kind == "text" {
            check_keys(
                shape,
                &[&["x", "y", "text", "size", "anchor", "color"], SHARED],
            )?;
            coordinate(&shape["x"])?;
            coordinate(&shape["y"])?;
            caption(&shape["text"], 160)?;
            optional_number(shape, "size", 9.0, 36.0, 13.0)?;
            if shape
                .get("anchor")
                .is_some_and(|v| !matches!(v.as_str(), Some("start" | "middle" | "end")))
            {
                return Err(invalid("Choose start, middle or end for the text anchor."));
            }
            return color(shape, "color", false);
        }
        self.geometry(kind, shape)
    }

    fn geometry(&mut self, kind: &str, shape: &Value) -> AnswerResult<()> {
        let fields: &[&str] = match kind {
            "line" | "arrow" | "dimension" => {
                point(&shape["from"])?;
                point(&shape["to"])?;
                if kind == "dimension" {
                    caption(&shape["text"], 80)?;
                    &["from", "to", "text"]
                } else {
                    &["from", "to"]
                }
            }
            "circle" | "ellipse" | "arc" => {
                coordinate(&shape["cx"])?;
                coordinate(&shape["cy"])?;
                if kind == "ellipse" {
                    length(&shape["rx"])?;
                    length(&shape["ry"])?;
                    &["cx", "cy", "rx", "ry"]
                } else {
                    length(&shape["r"])?;
                    if kind == "arc" {
                        coordinate(&shape["start"])?;
                        coordinate(&shape["end"])?;
                        arrow_flag(shape)?;
                        &["cx", "cy", "r", "start", "end", "arrow"]
                    } else {
                        &["cx", "cy", "r"]
                    }
                }
            }
            "rect" => {
                coordinate(&shape["x"])?;
                coordinate(&shape["y"])?;
                length(&shape["width"])?;
                length(&shape["height"])?;
                optional_number(shape, "radius", 0.0, 4096.0, 0.0)?;
                &["x", "y", "width", "height", "radius"]
            }
            "polyline" | "polygon" | "curve" => {
                let points = shape["points"]
                    .as_array()
                    .ok_or_else(|| invalid(POINT_HINT))?;
                let allowed = match kind {
                    "curve" => 3..=4,
                    "polygon" => 3..=512,
                    _ => 2..=512,
                };
                if !allowed.contains(&points.len()) {
                    return Err(invalid(POINT_HINT));
                }
                self.points += points.len();
                if self.points > 1536 {
                    return Err(invalid(BUDGET_HINT));
                }
                for pair in points {
                    point(pair)?;
                }
                if kind == "polygon" {
                    &["points"]
                } else {
                    arrow_flag(shape)?;
                    &["points", "arrow"]
                }
            }
            _ => {
                return Err(invalid(
                    "Choose circle, ellipse, rect, line, arrow, arc, curve, polyline, polygon, dimension, text or group.",
                ));
            }
        };
        check_keys(shape, &[fields, SHARED, PAINT])?;
        color(shape, "fill", true)?;
        color(shape, "color", true)?;
        optional_number(shape, "strokeWidth", 0.0, 16.0, 2.0)?;
        optional_number(shape, "opacity", 0.0, 1.0, 1.0)?;
        if shape.get("dashed").is_some_and(|v| !v.is_boolean()) {
            return Err(invalid("Set dashed to true or false."));
        }
        Ok(())
    }
}

fn check_keys(value: &Value, allowed: &[&[&str]]) -> AnswerResult<()> {
    let object = value.as_object().ok_or_else(|| invalid(CANVAS_HINT))?;
    for key in object.keys().map(String::as_str) {
        if !allowed.iter().any(|fields| fields.contains(&key)) {
            return Err(invalid(
                "Remove unsupported drawing fields. Use the documented numeric geometry, labels and theme colors only.",
            ));
        }
    }
    Ok(())
}

fn number(value: &Value, min: f64, max: f64, hint: &str) -> AnswerResult<f64> {
    value
        .as_f64()
        .filter(|n| (min..=max).contains(n))
        .ok_or_else(|| invalid(hint))
}

fn optional_number(
    shape: &Value,
    key: &str,
    min: f64,
    max: f64,
    default: f64,
) -> AnswerResult<f64> {
    let Some(value) = shape.get(key) else {
        return Ok(default);
    };
    number(
        value,
        min,
        max,
        &format!("Set {key} to a number between {min} and {max}."),
    )
}

fn coordinate(value: &Value) -> AnswerResult<f64> {
    number(
        value,
        -4096.0,
        4096.0,
        "Supply all coordinates and angles as numbers within ±4096.",
    )
}

fn length(value: &Value) -> AnswerResult<f64> {
    number(value, 0.0, 4096.0, "Use nonnegative lengths up to 4096.")
}

fn point(value: &Value) -> AnswerResult<()> {
    let pair = value
        .as_array()
        .filter(|p| p.len() == 2)
        .ok_or_else(|| invalid(POINT_HINT))?;
    for v in pair {
        coordinate(v)?;
    }
    Ok(())
}

fn arrow_flag(shape: &Value) -> AnswerResult<()> {
    if shape.get("arrow").is_some_and(|v| !v.is_boolean()) {
        return Err(invalid("Use arrow: true to add an arrowhead."));
    }
    Ok(())
}

fn color(shape: &Value, key: &str, allow_none: bool) -> AnswerResult<()> {
    if let Some(value) = shape.get(key)
        && !value
            .as_str()
            .is_some_and(|name| COLORS.contains(&name) && (allow_none || name != "none"))
    {
        return Err(invalid(
            "Use ink, muted, paper, blue, teal, green, gold, orange, red or violet. Use none for an unpainted stroke or fill.",
        ));
    }
    Ok(())
}

fn caption(value: &Value, limit: usize) -> AnswerResult<&str> {
    value
        .as_str()
        .filter(|text| {
            !text.trim().is_empty() && text.len() <= limit && !text.contains(char::is_control)
        })
        .ok_or_else(|| {
            AnswerError::Invalid(format!(
                "Use a short, nonblank line of plain text up to {limit} UTF-8 bytes."
            ))
        })
}
