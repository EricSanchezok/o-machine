// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Keep a useful primary series for every v1 reader. Optional annotations
//! add aligned comparisons and a position on a trend, never host actions.

use super::{Purpose, scalar};
use crate::contract::{AnswerResult, ChartStyle, invalid};
use serde_json::{Value, json};

pub(super) fn project(
    data: &Value,
    mut style: ChartStyle,
    purpose: Purpose,
    node: &mut Value,
) -> AnswerResult<()> {
    let observations = data
        .as_array()
        .filter(|rows| rows.len() <= 64)
        .ok_or_else(|| {
            invalid("Use an array of up to 64 numbers or {label,value} observations for a chart.")
        })?;
    let aligned = if separate_series(observations) {
        match align_series(observations) {
            Ok(aligned) => Some(aligned),
            Err(error) if purpose.checks_authoring() => return Err(error),
            // A historical record can have unrelated "series" fields. Keep
            // every value readable without joining unrelated groups by a line.
            Err(_) => {
                style = ChartStyle::Bar;
                node["style"] = "bar".into();
                None
            }
        }
    } else {
        None
    };
    let observations = aligned.as_deref().unwrap_or(observations);
    let mut points = Vec::with_capacity(observations.len());
    for (index, observation) in observations.iter().enumerate() {
        let label = observation
            .get("label")
            .map(scalar)
            .transpose()?
            .unwrap_or_else(|| (index + 1).to_string());
        if label.len() > 128 {
            return Err(invalid("Keep each chart label within 128 UTF-8 bytes."));
        }
        let value = chart_value(observation.get("value").unwrap_or(observation))?;
        points.push(json!({"label":label, "value":value}));
    }
    node["points"] = Value::Array(points);

    // Ignore unrecognized historical columns independently. A legacy 'x'
    // column must not suppress a valid comparison, or vice versa.
    if let Some(comparison) = optional_annotation(purpose, comparison(observations))? {
        node["comparison"] = comparison;
    }
    if let Some(index) = optional_annotation(purpose, selected_index(observations))? {
        node["selected_index"] = index.into();
    }
    if matches!(style, ChartStyle::Line)
        && let Some(positions) = optional_annotation(purpose, positions(observations))?
    {
        node["positions"] = positions.into();
    }
    Ok(())
}

fn optional_annotation<T>(
    purpose: Purpose,
    value: AnswerResult<Option<T>>,
) -> AnswerResult<Option<T>> {
    if purpose.checks_authoring() {
        value
    } else {
        Ok(value.unwrap_or_default())
    }
}

const SERIES_HINT: &str = "Use one point per category with a consistent primary series name and up to two matching comparisons, e.g. {\"label\":\"Mon\",\"series\":\"A\",\"value\":5,\"compare\":{\"B\":4,\"C\":7}}. Split more series into a choice or table.";

fn separate_series(rows: &[Value]) -> bool {
    let mut names = rows.iter().filter_map(|row| row.get("series")?.as_str());
    let Some(first) = names.next() else {
        return false;
    };
    names.any(|name| name != first)
}

/// Some datasets are grouped by series rather than by category. Align only
/// explicit, complete groups. Never draw a segment connecting different series.
fn align_series(rows: &[Value]) -> AnswerResult<Vec<Value>> {
    use std::collections::BTreeMap;

    let mut groups: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
    for row in rows {
        let name = row
            .get("series")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid(SERIES_HINT))?;
        if row.get("compare").is_some()
            || row.get("label").is_none()
            || row.get("selected").is_some_and(|flag| !flag.is_boolean())
        {
            return Err(invalid(SERIES_HINT));
        }
        groups.entry(name).or_default().push(row);
    }
    if groups.len() > 3 {
        return Err(invalid(SERIES_HINT));
    }
    let first = rows[0]["series"]
        .as_str()
        .ok_or_else(|| invalid(SERIES_HINT))?;
    let primary = groups.remove(first).ok_or_else(|| invalid(SERIES_HINT))?;
    if groups.values().any(|series| series.len() != primary.len()) {
        return Err(invalid(SERIES_HINT));
    }
    let mut aligned = Vec::with_capacity(primary.len());
    for (index, row) in primary.into_iter().enumerate() {
        let mut point = row.clone();
        for (name, series) in &groups {
            let other = series[index];
            if other["label"] != row["label"] || other.get("x") != row.get("x") {
                return Err(invalid(
                    "Align labels and x positions in the same order for every series. Use a table for missing values.",
                ));
            }
            point["compare"][*name] = other["value"].clone();
            if other.get("selected").is_some_and(|flag| flag == true) {
                point["selected"] = true.into();
            }
        }
        aligned.push(point);
    }
    Ok(aligned)
}

fn comparison(rows: &[Value]) -> AnswerResult<Option<Value>> {
    if !rows.iter().any(|row| row.get("compare").is_some()) {
        return Ok(None);
    }
    let primary = rows[0].get("series").and_then(Value::as_str);
    let names = rows[0]
        .get("compare")
        .and_then(Value::as_object)
        .filter(|map| (1..=2).contains(&map.len()))
        .ok_or_else(|| invalid(SERIES_HINT))?;
    let mut labels = std::collections::BTreeSet::new();
    if primary
        .into_iter()
        .chain(names.keys().map(String::as_str))
        .any(|name| name.trim().is_empty() || name.len() > 128 || !labels.insert(name.trim()))
    {
        return Err(invalid(
            "Use distinct series names of up to 128 UTF-8 bytes.",
        ));
    }
    let mut others = Vec::with_capacity(names.len());
    for name in names.keys() {
        let mut values = Vec::with_capacity(rows.len());
        for row in rows {
            let value = row
                .get("compare")
                .and_then(Value::as_object)
                .filter(|map| {
                    map.len() == names.len()
                        && row.get("series") == rows[0].get("series")
                        && row.get("series").is_none_or(Value::is_string)
                })
                .and_then(|map| map.get(name))
                .ok_or_else(|| invalid(SERIES_HINT))?;
            values.push(chart_value(value)?);
        }
        others.push(json!({"name":name,"values":values}));
    }
    Ok(Some(json!({"primary":primary, "others":others})))
}

fn positions(rows: &[Value]) -> AnswerResult<Option<Vec<f64>>> {
    if !rows.iter().any(|row| row.get("x").is_some()) {
        return Ok(None);
    }
    let mut positions = Vec::with_capacity(rows.len());
    for row in rows {
        let x = row
            .get("x")
            .and_then(Value::as_f64)
            .filter(|x| x.abs() <= 1e15 && positions.last().is_none_or(|last| last < x))
            .ok_or_else(|| invalid("Use strictly increasing numeric x values on every point, or omit x for equal spacing."))?;
        positions.push(x);
    }
    Ok(Some(positions))
}

fn selected_index(rows: &[Value]) -> AnswerResult<Option<usize>> {
    let mut selected = None;
    for (index, row) in rows.iter().enumerate() {
        match row.get("selected") {
            Some(Value::Bool(true)) if selected.is_none() => selected = Some(index),
            None | Some(Value::Bool(false)) => {}
            _ => {
                return Err(invalid(
                    "Use a boolean selected flag only for the current input. Leave other points unselected.",
                ));
            }
        }
    }
    Ok(selected)
}

fn chart_value(value: &Value) -> AnswerResult<f64> {
    value.as_f64().filter(|n| n.abs() <= 1e15).ok_or_else(|| {
        invalid("Use a finite numeric chart value within ±1 quadrillion. Put units in the heading.")
    })
}
