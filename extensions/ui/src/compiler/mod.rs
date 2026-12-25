// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The authoring grammar is a small XML-compatible JSX subset. Only typed
//! components survive compilation. No XML, expressions or styles reach a host view.

mod validation;

use crate::contract::{AnswerError, AnswerResult, Element, MAX_LAYOUT_BYTES, Widget, invalid};
use roxmltree::{Document, Node, ParsingOptions};
use serde_json::{Map, Value};

const MAX_DEPTH: usize = 8;
const MAX_ELEMENTS: usize = 96;
const ROOT_TAG: &str = "<Answer>";

pub(crate) fn parse(layout: &str) -> AnswerResult<Vec<Element>> {
    if layout.len() > MAX_LAYOUT_BYTES {
        return Err(invalid("Reduce the layout to 49152 UTF-8 bytes or less."));
    }
    let source = format!("{ROOT_TAG}{layout}</Answer>");
    let document = Document::parse_with_options(
        &source,
        ParsingOptions {
            nodes_limit: 512,
            ..ParsingOptions::default()
        },
    )
    .map_err(|e| {
        AnswerError::Invalid(format!(
            "Invalid layout near {}. Quote attributes, close tags and escape & and <.",
            location(e.pos())
        ))
    })?;
    let root = document.root_element();
    reject_mixed_text(root)?;
    root.children()
        .filter(Node::is_element)
        .map(|n| element(n, 1))
        .collect()
}

fn location(position: roxmltree::TextPos) -> String {
    let column = if position.row == 1 {
        position
            .col
            .saturating_sub(u32::try_from(ROOT_TAG.len()).unwrap_or_default())
            .max(1)
    } else {
        position.col
    };
    format!("line {}, column {column}", position.row)
}

fn element(node: Node<'_, '_>, depth: usize) -> AnswerResult<Element> {
    if depth > MAX_DEPTH {
        return Err(invalid("Use at most eight nested components."));
    }
    if node.tag_name().namespace().is_some() || node.attributes().any(|a| a.namespace().is_some()) {
        return Err(invalid(
            "Remove namespaces and use the documented component names.",
        ));
    }
    Ok(Element {
        widget: parse_widget(node)?,
        children: node
            .children()
            .filter(Node::is_element)
            .map(|n| element(n, depth + 1))
            .collect::<AnswerResult<_>>()?,
        when: node.attribute("when").map(str::to_owned),
        equals: node.attribute("equals").map(str::to_owned),
    })
}

fn parse_widget(node: Node<'_, '_>) -> AnswerResult<Widget> {
    let name = node.tag_name().name();
    let diagnostic = |hint: &str| {
        let tag = if validation::identifier(name) {
            name
        } else {
            "Component"
        };
        let position = location(node.document().text_pos_at(node.range().start));
        AnswerError::Invalid(format!("{tag} on {position}. {hint}"))
    };
    let mut attributes = Map::new();
    attributes.insert("type".to_owned(), name.into());
    for attr in node.attributes() {
        let value = attr.value();
        let parsed = match (name, attr.name()) {
            (_, "when" | "equals") => continue,
            (_, "type") => {
                return Err(diagnostic(
                    "Use a component tag instead of a type attribute.",
                ));
            }
            (_, "label")
                if value.split('{').skip(1).any(|part| {
                    part.split_once('}')
                        .is_some_and(|(key, _)| validation::identifier(key.trim()))
                }) =>
            {
                return Err(diagnostic(
                    "Use a fixed label. Put changing values in Heading, Text or the value of a Metric.",
                ));
            }
            ("Slider" | "NumberInput", "min" | "max" | "step" | "value") => {
                let number = value
                    .parse::<f64>()
                    .ok()
                    .filter(|n| n.is_finite())
                    .ok_or_else(|| diagnostic("Use finite numbers for numeric attributes."))?;
                Value::from(number)
            }
            ("CompleteTodo", "item") => value
                .parse::<u32>()
                .map(Value::from)
                .map_err(|_| diagnostic("Use a positive item number."))?,
            ("Toggle", "value") => value
                .parse::<bool>()
                .map(Value::from)
                .map_err(|_| diagnostic("Use true or false as the toggle value."))?,
            ("Tabs" | "Select", "options") => {
                Value::Array(value.split('|').map(|s| Value::from(s.trim())).collect())
            }
            _ => value.into(),
        };
        attributes.insert(attr.name().to_owned(), parsed);
    }
    if matches!(name, "Text" | "Heading") {
        let body = node
            .children()
            .filter(Node::is_text)
            .filter_map(|n| n.text())
            .collect::<String>();
        if !body.trim().is_empty()
            && attributes
                .insert("text".to_owned(), body.trim().into())
                .is_some()
        {
            return Err(diagnostic(
                "Provide text once, either inside the tag or as an attribute.",
            ));
        }
    } else {
        reject_mixed_text(node)?;
    }
    serde_json::from_value(Value::Object(attributes)).map_err(|e| {
        // Keep structural hints, never echo an attribute value from a private file.
        let message = e.to_string();
        let field = message
            .split('`')
            .nth(1)
            .filter(|s| validation::identifier(s));
        match field {
            Some(key) if message.starts_with("missing field") => {
                diagnostic(&format!("Add the required {key} attribute."))
            }
            Some(key) if message.starts_with("unknown field") => {
                diagnostic(&format!("Remove the unsupported {key} attribute."))
            }
            _ if name == "Chart" => diagnostic("Provide source and use bar or line for style."),
            _ => diagnostic("Check the component name and required attributes in the catalog."),
        }
    })
}

/// Composition and rendering share the same single-pass interpolation rules.
/// An opening brace can be escaped as "{{". Substitutions are always literals.
pub(crate) fn interpolate(
    template: &str,
    value: impl Fn(&str) -> AnswerResult<String>,
) -> AnswerResult<String> {
    let mut rest = template;
    let mut result = String::new();
    while let Some((prefix, tail)) = rest.split_once('{') {
        result.push_str(prefix);
        if let Some(literal) = tail.strip_prefix('{') {
            result.push('{');
            rest = literal;
            continue;
        }
        let (name, remaining) = tail
            .split_once('}')
            .ok_or_else(|| invalid("Close each {field} or type {{ for a literal brace."))?;
        result.push_str(&value(name.trim())?);
        if result.len() > 8192 {
            return Err(invalid("Reduce the displayed text to 8192 UTF-8 bytes."));
        }
        rest = remaining;
    }
    result.push_str(rest);
    if result.len() > 8192 {
        return Err(invalid("Reduce the displayed text to 8192 UTF-8 bytes."));
    }
    Ok(result)
}

fn reject_mixed_text(node: Node<'_, '_>) -> AnswerResult<()> {
    if node
        .children()
        .any(|n| n.is_text() && !n.text().unwrap_or_default().trim().is_empty())
    {
        Err(invalid("Wrap ordinary text in Text or Heading."))
    } else {
        Ok(())
    }
}
