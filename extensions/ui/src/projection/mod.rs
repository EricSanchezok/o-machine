// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Resolve inert fields on the native side. Programs cannot emit controls,
//! actions, style, external links or arbitrary view types.

mod chart;
mod drawing;
use crate::contract::{Answer, AnswerError, AnswerResult, Element, Widget, invalid};
use serde_json::{Value, json};
use std::{cmp::Ordering, collections::BTreeMap};

/// V1 readers ignored extra record columns. Diagnose malformed optional
/// annotations during composition without breaking those historical records.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Purpose {
    #[cfg(feature = "host")]
    Preflight,
    #[cfg(feature = "client")]
    Display,
}

impl Purpose {
    fn checks_authoring(self) -> bool {
        match self {
            #[cfg(feature = "host")]
            Self::Preflight => true,
            #[cfg(feature = "client")]
            Self::Display => false,
        }
    }
}

struct Projection<'a> {
    purpose: Purpose,
    answer: &'a Answer,
    state: &'a Value,
    output: &'a Value,
    data: &'a Value,
}

#[derive(Clone, Copy, Default)]
struct ViewSize {
    bytes: usize,
    shapes: usize,
    points: usize,
}

impl ViewSize {
    fn include(&mut self, other: Self) -> AnswerResult<()> {
        self.bytes += other.bytes;
        self.shapes += other.shapes;
        self.points += other.points;
        if self.shapes > 256 || self.points > 3072 {
            return Err(invalid(
                "Keep all visible drawings together within 256 shapes and 3072 points.",
            ));
        }
        if self.bytes > 256 * 1024 {
            return Err(AnswerError::Computation);
        }
        Ok(())
    }

    fn peak(self, other: Self) -> Self {
        Self {
            bytes: self.bytes.max(other.bytes),
            shapes: self.shapes.max(other.shapes),
            points: self.points.max(other.points),
        }
    }
}

// A selector shows at most one of its values. Group by visibility condition
// across layout containers, then charge each selector's largest alternative.
// The reader only visits the visible path and never allocates alternatives.
#[derive(Default)]
struct ViewBudget<'a> {
    size: ViewSize,
    selectors: BTreeMap<&'a str, BTreeMap<&'a str, Self>>,
}

impl ViewBudget<'_> {
    fn finish(mut self) -> AnswerResult<ViewSize> {
        for alternatives in self.selectors.into_values() {
            let mut largest = ViewSize::default();
            for branch in alternatives.into_values() {
                largest = largest.peak(branch.finish()?);
            }
            self.size.include(largest)?;
        }
        Ok(self.size)
    }
}

/// Keep fixed-data checks and client rendering on the same vocabulary.
/// The producer can project a static document without invoking any program.
pub(crate) fn render(
    purpose: Purpose,
    answer: &Answer,
    state: &Value,
    output: &Value,
    data: &Value,
) -> AnswerResult<Vec<Value>> {
    let projection = Projection {
        purpose,
        answer,
        state,
        output,
        data,
    };
    let mut budget = ViewBudget::default();
    let elements = projection.children(&answer.elements, &mut budget)?;
    budget.finish()?;
    if elements.is_empty() {
        return Err(invalid(
            "Show at least one component at the starting values.",
        ));
    }
    Ok(elements)
}

impl<'a> Projection<'a> {
    fn resolve(&self, key: &str) -> Option<&'a Value> {
        self.state
            .get(key)
            .or_else(|| self.output.get(key))
            .or_else(|| self.data.get(key))
    }

    fn lookup(&self, key: &str) -> AnswerResult<&'a Value> {
        self.resolve(key).ok_or(AnswerError::Computation)
    }

    fn text(&self, template: &str) -> AnswerResult<String> {
        crate::compiler::interpolate(template, |key| self.scalar_field(key))
    }

    fn scalar_field(&self, key: &str) -> AnswerResult<String> {
        match self.resolve(key) {
            Some(value) => scalar(value),
            // Only a declared file or program result can be missing at preflight.
            None if self.purpose.checks_authoring() => Ok(String::new()),
            None => Err(AnswerError::Computation),
        }
    }

    fn children(
        &self,
        elements: &'a [Element],
        budget: &mut ViewBudget<'a>,
    ) -> AnswerResult<Vec<Value>> {
        let mut rendered = Vec::with_capacity(elements.len());
        let preflight = self.purpose.checks_authoring();
        for element in elements {
            let visible = match element.when.as_deref().map(|key| self.resolve(key)) {
                None => true,
                Some(Some(value)) => match &element.equals {
                    Some(expected) => &scalar(value)? == expected,
                    None => value.as_bool().ok_or(AnswerError::Computation)?,
                },
                Some(None) if self.purpose.checks_authoring() => true,
                Some(None) => return Err(AnswerError::Computation),
            };
            if !visible && !preflight {
                continue;
            }
            let branch = if preflight && let Some(key) = element.when.as_deref() {
                let value = element.equals.as_deref().unwrap_or("true");
                let choices = budget.selectors.entry(key).or_default();
                choices.entry(value).or_default()
            } else {
                &mut *budget
            };
            let mut size = ViewSize::default();
            let mut node = self.widget(&element.widget, &mut size)?;
            size.bytes = serde_json::to_vec(&node)
                .map_err(|_| AnswerError::Computation)?
                .len();
            branch.size.include(size)?;
            if !element.children.is_empty() {
                let children = self.children(&element.children, branch)?;
                if children.is_empty() {
                    continue;
                }
                node["children"] = Value::Array(children);
            }
            if visible {
                rendered.push(node);
            }
        }
        Ok(rendered)
    }

    fn widget(&self, widget: &Widget, size: &mut ViewSize) -> AnswerResult<Value> {
        // An external file or calculation can supply one figure without
        // preventing validation of the other, already known figures.
        let mut node = match widget {
            Widget::Chart { source, .. }
            | Widget::Path { source, .. }
            | Widget::Table { source, .. }
            | Widget::Drawing { source, .. }
                if self.purpose.checks_authoring() && self.resolve(source).is_none() =>
            {
                return Ok(Value::Null);
            }
            Widget::Chart { style, .. } => json!({"type":"Chart","style":style}),
            Widget::Table { .. } => json!({"type":"Table"}),
            Widget::Drawing { label, select, .. } => {
                let mut node = json!({"type":"Drawing","label":label});
                if let Some(id) = select {
                    node["select"] = id.clone().into();
                }
                node
            }
            Widget::Image { label, source } => json!({
                "type":"Image", "label":label,
                "source": self.answer.aliases.get(source).unwrap_or(source)
            }),
            Widget::Path { label, .. } => json!({"type":"Path","label":label}),
            _ => serde_json::to_value(widget).map_err(|_| AnswerError::Computation)?,
        };
        if let Some((id, _)) = widget.control() {
            node["value"] = self.lookup(id)?.clone();
        }
        match widget {
            Widget::Heading { text } | Widget::Text { text } => {
                node["text"] = self.text(text)?.into();
            }
            Widget::Metric { value, .. } => node["value"] = self.text(value)?.into(),
            Widget::Continue { message } => node["message"] = self.text(message)?.into(),
            Widget::Chart { source, style } => {
                chart::project(self.lookup(source)?, *style, self.purpose, &mut node)?;
            }
            Widget::Table {
                source,
                filter,
                sort,
            } => {
                let query = filter
                    .as_deref()
                    .map(|key| self.scalar_field(key))
                    .transpose()?
                    .unwrap_or_default();
                let (columns, rows, total) = table(self.lookup(source)?, &query, sort.as_deref(), self.purpose)
                    .map_err(|_| invalid("Use up to 4096 records with the same 1–8 columns. Sort by an existing column. Use scalar cells up to 512 UTF-8 bytes."))?;
                node["columns"] = columns;
                node["rows"] = rows;
                node["total"] = total.into();
            }
            Widget::Drawing { source, select, .. } => {
                let scene = self.lookup(source)?;
                if let Some(id) = select {
                    node["value"] = self.lookup(id)?.clone();
                }
                let figure = drawing::validate(scene, self.answer, select.as_deref())?;
                size.shapes = figure.shapes;
                size.points = figure.points;
                node["scene"] = scene.clone();
            }
            Widget::Path { source, .. } => {
                let points = self
                    .lookup(source)?
                    .as_array()
                    .ok_or_else(|| invalid("Give Path an array of [x,y] points."))?;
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
                    return Err(invalid(
                        "Use 2–512 [x,y] points with both coordinates between 0 and 100.",
                    ));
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

fn table(
    source: &Value,
    query: &str,
    sort: Option<&str>,
    purpose: Purpose,
) -> AnswerResult<(Value, Value, usize)> {
    let records = source
        .as_array()
        .filter(|r| r.len() <= 4096)
        .ok_or(AnswerError::Computation)?;
    let Some(first) = records.first() else {
        return Ok((json!([]), json!([]), 0));
    };
    let mut columns: Vec<_> = first
        .as_object()
        .filter(|r| (1..=8).contains(&r.len()))
        .ok_or(AnswerError::Computation)?
        .keys()
        .collect();
    // Keep table order independent of serde_json feature unification by the host.
    columns.sort_unstable();
    if columns.iter().any(|s| s.len() > 128) {
        return Err(AnswerError::Computation);
    }
    if purpose.checks_authoring()
        && sort.is_some_and(|key| !columns.iter().any(|c| c.as_str() == key))
    {
        return Err(AnswerError::Computation);
    }
    let query = query.to_lowercase();
    let mut matches = Vec::new();
    for record in records {
        let fields = record.as_object().ok_or(AnswerError::Computation)?;
        // A filter or the 40-row preview must not hide mistakes in later
        // records. Older documents may deliberately contain sparse columns.
        if purpose.checks_authoring() {
            if fields.len() != columns.len() {
                return Err(AnswerError::Computation);
            }
            for column in &columns {
                let value = fields
                    .get(column.as_str())
                    .ok_or(AnswerError::Computation)?;
                if scalar(value)?.len() > 512 {
                    return Err(AnswerError::Computation);
                }
            }
        }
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
