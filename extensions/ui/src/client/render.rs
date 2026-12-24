// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Resolve inert fields on the native side. Programs cannot emit controls,
//! actions, style, external links or arbitrary view types.

use super::PreparedAnswer;
use crate::contract::{AnswerError, AnswerResult, Element, Widget};
use serde_json::{Value, json};
use std::cmp::Ordering;

struct Fields<'a> {
    state: &'a Value,
    output: &'a Value,
    data: &'a Value,
    remaining: usize,
}

impl PreparedAnswer {
    pub(super) fn render(&self, state: &Value, output: &Value) -> AnswerResult<Vec<Value>> {
        let mut fields = Fields {
            state,
            output,
            data: &self.data,
            remaining: 256 * 1024,
        };
        let elements = fields.children(&self.answer.elements)?;
        if elements.is_empty() {
            return Err(AnswerError::Computation);
        }
        Ok(elements)
    }
}

impl Fields<'_> {
    fn lookup(&self, key: &str) -> AnswerResult<&Value> {
        self.state
            .get(key)
            .or_else(|| self.output.get(key))
            .or_else(|| self.data.get(key))
            .ok_or(AnswerError::Computation)
    }

    fn text(&self, template: &str) -> AnswerResult<String> {
        crate::compiler::interpolate(template, |key| scalar(self.lookup(key)?))
    }

    fn children(&mut self, elements: &[Element]) -> AnswerResult<Vec<Value>> {
        let mut rendered = Vec::with_capacity(elements.len());
        for element in elements {
            if let Some(key) = &element.when {
                let value = self.lookup(key)?;
                let visible = if let Some(expected) = &element.equals {
                    &scalar(value)? == expected
                } else {
                    value.as_bool().ok_or(AnswerError::Computation)?
                };
                if !visible {
                    continue;
                }
            }
            let mut node = self.widget(&element.widget)?;
            let bytes = serde_json::to_vec(&node).map_err(|_| AnswerError::Computation)?;
            self.remaining = self
                .remaining
                .checked_sub(bytes.len())
                .ok_or(AnswerError::Computation)?;
            if !element.children.is_empty() {
                node["children"] = Value::Array(self.children(&element.children)?);
            }
            rendered.push(node);
        }
        Ok(rendered)
    }

    fn widget(&self, widget: &Widget) -> AnswerResult<Value> {
        let mut node = serde_json::to_value(widget).map_err(|_| AnswerError::Computation)?;
        if let Some((id, _)) = widget.control() {
            node["value"] = self.lookup(id)?.clone();
        }
        match widget {
            Widget::Heading { text } | Widget::Text { text } => {
                node["text"] = self.text(text)?.into();
            }
            Widget::Metric { value, .. } => node["value"] = self.text(value)?.into(),
            Widget::Continue { message } => node["message"] = self.text(message)?.into(),
            Widget::Chart { source, .. } => node["points"] = chart_points(self.lookup(source)?)?,
            Widget::Table {
                source,
                filter,
                sort,
            } => {
                let query = filter
                    .as_deref()
                    .map(|key| self.lookup(key).and_then(scalar))
                    .transpose()?
                    .unwrap_or_default();
                let (columns, rows, total) = table(self.lookup(source)?, &query, sort.as_deref())?;
                node["columns"] = columns;
                node["rows"] = rows;
                node["total"] = total.into();
            }
            Widget::Path { source, .. } => {
                let points = self
                    .lookup(source)?
                    .as_array()
                    .ok_or(AnswerError::Computation)?;
                if !(2..=512).contains(&points.len())
                    || !points.iter().all(|p| {
                        p.as_array().is_some_and(|pair| {
                            pair.len() == 2
                                && pair
                                    .iter()
                                    .all(|n| n.as_f64().is_some_and(|f| (0.0..=100.0).contains(&f)))
                        })
                    })
                {
                    return Err(AnswerError::Computation);
                }
                node["points"] = Value::Array(points.clone());
            }
            _ => {}
        }
        Ok(node)
    }
}

fn scalar(value: &Value) -> AnswerResult<String> {
    match value {
        Value::String(s) if s.len() <= 4096 => Ok(s.clone()),
        Value::Bool(b) => Ok(b.to_string()),
        Value::Number(n) => Ok(n
            .as_f64()
            .filter(|_| n.is_f64())
            .map_or_else(|| n.to_string(), |v| v.to_string())),
        Value::Null => Ok(String::new()),
        _ => Err(AnswerError::Computation),
    }
}

fn chart_points(value: &Value) -> AnswerResult<Value> {
    let points = value
        .as_array()
        .filter(|pts| pts.len() <= 64)
        .ok_or(AnswerError::Computation)?;
    let mut result = Vec::with_capacity(points.len());
    for (index, p) in points.iter().enumerate() {
        let label = p
            .get("label")
            .map(scalar)
            .transpose()?
            .unwrap_or_else(|| (index + 1).to_string());
        if label.len() > 128 {
            return Err(AnswerError::Computation);
        }
        let amount = p
            .get("value")
            .unwrap_or(p)
            .as_f64()
            .filter(|n| n.abs() <= 1e15)
            .ok_or(AnswerError::Computation)?;
        result.push(json!({"label":label,"value":amount}));
    }
    Ok(Value::Array(result))
}

fn compare(left: Option<&Value>, right: Option<&Value>) -> Ordering {
    match (left, right) {
        (Some(a), Some(b)) => match (a.as_f64(), b.as_f64()) {
            (Some(x), Some(y)) => x.total_cmp(&y),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            _ => a.as_str().cmp(&b.as_str()),
        },
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn table(source: &Value, query: &str, sort: Option<&str>) -> AnswerResult<(Value, Value, usize)> {
    let records = source
        .as_array()
        .filter(|r| r.len() <= 4096)
        .ok_or(AnswerError::Computation)?;
    let Some(first) = records.first() else {
        return Ok((json!([]), json!([]), 0));
    };
    let columns: Vec<_> = first
        .as_object()
        .filter(|r| (1..=8).contains(&r.len()))
        .ok_or(AnswerError::Computation)?
        .keys()
        .collect();
    if columns.iter().any(|s| s.len() > 128) {
        return Err(AnswerError::Computation);
    }
    let query = query.to_lowercase();
    let mut matches = Vec::new();
    for record in records {
        let fields = record.as_object().ok_or(AnswerError::Computation)?;
        if query.is_empty()
            || fields
                .values()
                .filter_map(|value| scalar(value).ok())
                .any(|s| s.to_lowercase().contains(&query))
        {
            matches.push(fields);
        }
    }
    if let Some(key) = sort {
        matches.sort_by(|a, b| compare(a.get(key), b.get(key)));
    }
    let total = matches.len();
    let mut rows = Vec::new();
    for record in matches.into_iter().take(40) {
        let mut row = Vec::new();
        for column in &columns {
            let text = scalar(record.get(column.as_str()).unwrap_or(&Value::Null))?;
            if text.len() > 512 {
                return Err(AnswerError::Computation);
            }
            row.push(text);
        }
        rows.push(row);
    }
    Ok((json!(columns), json!(rows), total))
}
