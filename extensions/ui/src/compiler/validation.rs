// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{MAX_DEPTH, MAX_ELEMENTS};
use crate::contract::{Answer, AnswerError, AnswerResult, Element, ResourceKind, Widget, invalid};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn identifier(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 48
        && name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
        && !matches!(name, "constructor" | "prototype" | "__proto__")
}

fn field_error(name: &str, hint: &str) -> AnswerError {
    if identifier(name) {
        AnswerError::Invalid(format!("Field {name}. {hint}"))
    } else {
        invalid(
            "Use a plain field name starting with a letter, up to 48 ASCII letters, digits, - or _. Compute expressions in the program.",
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Binding {
    Control,
    Choice,
    Data,
    Image,
    // Program files and button IDs identify behavior, never a display value.
    Reserved,
}

impl Answer {
    pub(crate) fn validate(&self) -> AnswerResult<()> {
        if self.resources.len() + self.aliases.len() > proto::presentation::MAX_PRESENTATION_ASSETS
        {
            return Err(invalid(
                "Use up to 32 assets including the optional program.",
            ));
        }
        let mut bindings = BTreeMap::new();
        let mut program = false;
        for resource in &self.resources {
            let kind = match resource.kind {
                ResourceKind::Data => Binding::Data,
                ResourceKind::Image => Binding::Image,
                ResourceKind::Program => {
                    if program {
                        return Err(invalid("Use a single calculation program."));
                    }
                    program = true;
                    Binding::Reserved
                }
            };
            if !identifier(&resource.name)
                || bindings.insert(resource.name.as_str(), kind).is_some()
            {
                return Err(field_error(
                    &resource.name,
                    "Give each resource a unique name.",
                ));
            }
        }
        for (name, target) in &self.aliases {
            let kind = bindings
                .get(target.as_str())
                .copied()
                .ok_or_else(|| invalid("Reference an existing data or image resource."))?;
            if !identifier(name)
                || self.aliases.contains_key(target)
                || kind == Binding::Reserved
                || bindings.insert(name, kind).is_some()
            {
                return Err(invalid(
                    "Use distinct names for data or images and reference the original name directly.",
                ));
            }
        }
        let mut count = 0;
        validate_tree(&self.elements, 1, &mut count)?;
        // Resolve references only after collecting all IDs. A control below a
        // chart is just as ineligible to supply its points as one above it.
        for widget in self.widgets() {
            let (id, kind) = if let Widget::LocalButton { id, .. } = widget {
                if !program {
                    return Err(invalid(
                        "A LocalButton requires a program. Use Continue to prepare a reply.",
                    ));
                }
                (id.as_str(), Binding::Reserved)
            } else if let Some((id, value)) = widget.control() {
                if !widget.accepts(&value) {
                    return Err(field_error(
                        id,
                        "Set the initial value within its range, step or options.",
                    ));
                }
                let kind = if matches!(widget, Widget::Tabs { .. } | Widget::Select { .. }) {
                    Binding::Choice
                } else {
                    Binding::Control
                };
                (id, kind)
            } else {
                continue;
            };
            if !identifier(id) || bindings.insert(id, kind).is_some() {
                return Err(field_error(
                    id,
                    "Give each control and resource a distinct name.",
                ));
            }
        }
        self.validate_bindings(&bindings, program)
    }

    fn validate_bindings(
        &self,
        bindings: &BTreeMap<&str, Binding>,
        program: bool,
    ) -> AnswerResult<()> {
        let data_or_output = |name: &str| match bindings.get(name) {
            Some(Binding::Data) => true,
            None => program && identifier(name),
            _ => false,
        };
        let check_field = |name: &str| {
            if matches!(bindings.get(name), Some(Binding::Control | Binding::Choice))
                || data_or_output(name)
            {
                Ok(())
            } else {
                Err(field_error(
                    name,
                    "Bind fields to control values, named JSON data or values returned by the program.",
                ))
            }
        };
        for element in self.walk() {
            if let Some(key) = &element.when {
                check_field(key)?;
            }
            match &element.widget {
                Widget::Image { source, .. }
                    if bindings.get(source.as_str()) != Some(&Binding::Image) =>
                {
                    return Err(field_error(source, "Reference a declared image by name."));
                }
                Widget::Table { source, .. }
                | Widget::Chart { source, .. }
                | Widget::Path { source, .. }
                | Widget::Drawing { source, .. }
                    if !data_or_output(source) =>
                {
                    return Err(field_error(
                        source,
                        "Choose a named data source or a separate field returned by the program.",
                    ));
                }
                Widget::Drawing {
                    select: Some(key), ..
                } if bindings.get(key.as_str()) != Some(&Binding::Choice) => {
                    return Err(field_error(
                        key,
                        "Bind select to a Tabs or Select control and match its options with part labels.",
                    ));
                }
                Widget::Table {
                    filter: Some(key), ..
                } => check_field(key)?,
                Widget::Heading { text: template }
                | Widget::Text { text: template }
                | Widget::Metric {
                    value: template, ..
                }
                | Widget::Continue { message: template } => {
                    super::interpolate(template, |name| check_field(name).map(|()| String::new()))?;
                }
                _ => {}
            }
        }
        Ok(())
    }
}

fn validate_tree(elements: &[Element], depth: usize, count: &mut usize) -> AnswerResult<()> {
    *count += elements.len();
    if elements.is_empty() || *count > MAX_ELEMENTS || depth > MAX_DEPTH {
        return Err(invalid(
            "Provide a nonempty layout of up to 96 components and eight levels.",
        ));
    }
    for element in elements {
        if element
            .when
            .as_deref()
            .is_some_and(|name| !identifier(name))
            || (element.equals.is_some() && element.when.is_none())
        {
            return Err(invalid(
                "Use when with a field name and an optional equals value.",
            ));
        }
        let container = matches!(
            element.widget,
            Widget::Stack {}
                | Widget::Row {}
                | Widget::Grid {}
                | Widget::Section { .. }
                | Widget::Details { .. }
        );
        if container {
            validate_tree(&element.children, depth + 1, count)?;
        } else if !element.children.is_empty() {
            return Err(invalid(
                "Place children inside Stack, Grid, Row, Section or Details.",
            ));
        }
        validate_widget(&element.widget)?;
    }
    Ok(())
}

fn validate_widget(widget: &Widget) -> AnswerResult<()> {
    let label = match widget {
        Widget::NumberInput { min, max, .. }
            if [min, max].into_iter().flatten().any(|n| n.abs() > 1e12) =>
        {
            return Err(invalid("Limit the numeric range to ±1 trillion."));
        }
        Widget::Table {
            sort: Some(key), ..
        } => return check_text(key, 128),
        Widget::Heading { text } | Widget::Text { text } => return check_text(text, 4096),
        Widget::Continue { message } => return check_text(message, 2048),
        Widget::CompleteTodo {
            bot,
            item,
            revision,
        } => {
            if bot.is_empty()
                || bot.len() > 128
                || bot.chars().any(char::is_whitespace)
                || *item == 0
                || !revision.parse::<u64>().is_ok_and(|n| n > 0)
            {
                return Err(invalid(
                    "Use the exact Bot ID, positive item number and existing list revision.",
                ));
            }
            return Ok(());
        }
        Widget::Select { label, options, .. } | Widget::Tabs { label, options, .. } => {
            if !(2..=12).contains(&options.len())
                || options.iter().any(|s| s.trim().is_empty() || s.len() > 128)
                || options.iter().collect::<BTreeSet<_>>().len() != options.len()
            {
                return Err(invalid("Provide 2 to 12 unique options separated by |."));
            }
            label
        }
        Widget::Slider {
            label,
            min,
            max,
            step,
            ..
        } => {
            let steps = (max - min) / step;
            if min.abs() > 1.0e12
                || max.abs() > 1.0e12
                || *step <= 0.0
                || !(1.0..=100_000.0).contains(&steps)
                || (steps - steps.round()).abs() > 0.000_001
            {
                return Err(invalid(
                    "Choose an increasing slider range with 1 to 100000 equal steps.",
                ));
            }
            label
        }
        Widget::Metric { label, value } => {
            check_text(value, 256)?;
            label
        }
        Widget::NumberInput { label, .. }
        | Widget::TextInput { label, .. }
        | Widget::Toggle { label, .. }
        | Widget::Section { label }
        | Widget::Details { label }
        | Widget::Drawing { label, .. }
        | Widget::LocalButton { label, .. }
        | Widget::Path { label, .. }
        | Widget::Image { label, .. } => label,
        _ => return Ok(()),
    };
    check_text(label, 256)
}

fn check_text(text: &str, limit: usize) -> AnswerResult<()> {
    if text.trim().is_empty() || text.len() > limit {
        return Err(crate::contract::AnswerError::Invalid(format!(
            "Provide nonblank text up to {limit} UTF-8 bytes."
        )));
    }
    Ok(())
}
