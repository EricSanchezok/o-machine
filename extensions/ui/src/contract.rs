// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Portable, inert answer vocabulary. The same checks apply to every producer.

use proto::{BlobId, PresentationDocument, PresentationFormats};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

pub const FORMAT: &str = "om-ui-v1";
pub const ILLUSTRATION_FORMAT: &str = "om-ui-v2";
pub const SHARED_ASSET_FORMAT: &str = "om-ui-v3";
const SUPPORTED_FORMATS: [&str; 3] = [FORMAT, ILLUSTRATION_FORMAT, SHARED_ASSET_FORMAT];
pub const MAX_LAYOUT_BYTES: usize = 48 * 1024;
pub const MAX_PROGRAM_BYTES: usize = 48 * 1024;
pub const MAX_DATA_BYTES: usize = 512 * 1024;
pub const MAX_COMBINED_DATA_BYTES: usize = 1024 * 1024;
pub const MAX_IMAGE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_TOTAL_BYTES: usize = 4 * 1024 * 1024;

pub fn formats() -> PresentationFormats {
    PresentationFormats::try_from_formats(SUPPORTED_FORMATS).unwrap_or_default()
}

/// A presentation for a different renderer stays invisible to this client.
pub fn document_id(part: &proto::event::Part) -> Option<BlobId> {
    let reference = proto::Presentation::from_part(part).ok()??;
    SUPPORTED_FORMATS
        .contains(&reference.format.as_str())
        .then_some(reference.blob_id)
}

#[derive(Debug, thiserror::Error)]
pub enum AnswerError {
    #[error("{0}")]
    Invalid(String),
    #[error("A referenced file is unavailable. Use an existing file or reply with text.")]
    Unavailable,
    /// Preserve verified authorization and identity failures until the
    /// consuming runtime can apply its normal session policy.
    #[cfg(feature = "client")]
    #[error("The answer could not be downloaded.")]
    Download(#[from] sdk::GatewayError),
    #[error(
        "The calculation exceeded its limits or returned invalid data. Simplify it or reply with text."
    )]
    Computation,
    #[error("Reopen the answer before changing its controls.")]
    Stale,
}

pub type AnswerResult<T> = Result<T, AnswerError>;

pub(crate) fn invalid(reason: &str) -> AnswerError {
    AnswerError::Invalid(reason.to_owned())
}

/// Entry i describes exactly asset i in the enclosing presentation.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resource {
    pub name: String,
    pub kind: ResourceKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceKind {
    Data,
    Image,
    Program,
}

impl ResourceKind {
    pub const fn byte_limit(self) -> usize {
        match self {
            Self::Data => MAX_DATA_BYTES,
            Self::Image => MAX_IMAGE_BYTES,
            Self::Program => MAX_PROGRAM_BYTES,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Answer {
    pub(crate) elements: Vec<Element>,
    pub(crate) resources: Vec<Resource>,
    /// Additional names refer directly to a listed resource. No alias chains.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) aliases: BTreeMap<String, String>,
}

impl Answer {
    /// Compile the trusted vocabulary only. Data and program bytes stay out of the layout.
    pub fn compile(layout: &str, resources: Vec<Resource>) -> AnswerResult<Self> {
        let answer = Self {
            elements: crate::compiler::parse(layout)?,
            resources,
            aliases: BTreeMap::new(),
        };
        answer.validate()?;
        Ok(answer)
    }

    // Keep ordinary charts and historical diagrams readable on v1 clients.
    fn format(&self) -> &'static str {
        if !self.aliases.is_empty() {
            SHARED_ASSET_FORMAT
        } else if self
            .widgets()
            .any(|widget| matches!(widget, Widget::Drawing { .. } | Widget::Details { .. }))
        {
            ILLUSTRATION_FORMAT
        } else {
            FORMAT
        }
    }

    pub fn document(&self, assets: Vec<BlobId>) -> AnswerResult<PresentationDocument> {
        if assets.len() != self.resources.len() {
            return Err(invalid("Include one file for each named resource."));
        }
        let mut manifest = self.clone();
        let mut unique = Vec::with_capacity(assets.len());
        let mut resources: Vec<Resource> = Vec::with_capacity(assets.len());
        for (resource, id) in manifest.resources.into_iter().zip(assets) {
            if let Some(position) = unique.iter().position(|existing| existing == &id) {
                let original = &resources[position];
                if original.kind != resource.kind || resource.kind == ResourceKind::Program {
                    return Err(invalid("Use a separate file for each kind of input."));
                }
                manifest
                    .aliases
                    .insert(resource.name, original.name.clone());
            } else {
                resources.push(resource);
                unique.push(id);
            }
        }
        manifest.resources = resources;
        let Value::Object(content) =
            serde_json::to_value(&manifest).map_err(|_| invalid("Invalid layout."))?
        else {
            return Err(invalid("Invalid document."));
        };
        let document = PresentationDocument {
            version: 1,
            format: manifest.format().to_owned(),
            content,
            assets: unique,
        };
        document
            .to_blob()
            .map_err(|_| invalid("Use valid file IDs and a simpler layout with less nesting."))?;
        Ok(document)
    }

    pub fn from_document(document: &PresentationDocument) -> AnswerResult<Self> {
        if document.version != 1 || !SUPPORTED_FORMATS.contains(&document.format.as_str()) {
            return Err(invalid("Unsupported answer format."));
        }
        document.to_blob().map_err(invalid)?;
        let answer: Self = serde_json::from_value(Value::Object(document.content.clone()))
            .map_err(|_| invalid("Invalid component or resource."))?;
        if !answer.aliases.is_empty() && document.format != SHARED_ASSET_FORMAT {
            return Err(invalid(
                "Use the shared asset format for additional resource names.",
            ));
        }
        if document.format == FORMAT && answer.format() != FORMAT {
            return Err(invalid(
                "Use the illustration format for Drawing and Details.",
            ));
        }
        if answer.resources.len() != document.assets.len() {
            return Err(invalid("Incomplete resource manifest."));
        }
        answer.validate()?;
        Ok(answer)
    }

    pub fn initial_state(&self) -> Map<String, Value> {
        let mut state = Map::new();
        for widget in self.widgets() {
            if let Some((id, value)) = widget.control() {
                state.insert(id.to_owned(), value);
            }
        }
        state
    }

    #[cfg(any(feature = "client", feature = "host"))]
    pub(crate) fn choice_options(&self, key: &str) -> Option<&[String]> {
        self.widgets().find_map(|widget| match widget {
            Widget::Tabs { id, options, .. } | Widget::Select { id, options, .. } if id == key => {
                Some(options.as_slice())
            }
            _ => None,
        })
    }

    pub(crate) fn widgets(&self) -> impl Iterator<Item = &Widget> {
        self.walk().map(|element| &element.widget)
    }

    pub(crate) fn walk(&self) -> impl Iterator<Item = &Element> {
        let mut pending: Vec<_> = self.elements.iter().rev().collect();
        std::iter::from_fn(move || {
            let element = pending.pop()?;
            pending.extend(element.children.iter().rev());
            Some(element)
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Element {
    pub widget: Widget,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<Element>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub equals: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", deny_unknown_fields)]
pub(crate) enum Widget {
    Stack {},
    Row {},
    Grid {},
    Section {
        label: String,
    },
    Details {
        label: String,
    },
    Heading {
        text: String,
    },
    Text {
        text: String,
    },
    Metric {
        label: String,
        value: String,
    },
    Image {
        source: String,
        label: String,
    },
    Chart {
        source: String,
        #[serde(default)]
        style: ChartStyle,
    },
    Table {
        source: String,
        filter: Option<String>,
        sort: Option<String>,
    },
    Drawing {
        source: String,
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        select: Option<String>,
    },
    Path {
        source: String,
        label: String,
    },
    Slider {
        id: String,
        label: String,
        value: f64,
        min: f64,
        max: f64,
        #[serde(default = "unit_step")]
        step: f64,
    },
    NumberInput {
        id: String,
        label: String,
        value: f64,
        min: Option<f64>,
        max: Option<f64>,
    },
    TextInput {
        id: String,
        label: String,
        #[serde(default)]
        value: String,
    },
    Toggle {
        id: String,
        label: String,
        #[serde(default)]
        value: bool,
    },
    Select {
        id: String,
        label: String,
        options: Vec<String>,
        value: String,
    },
    Tabs {
        id: String,
        label: String,
        options: Vec<String>,
        value: String,
    },
    LocalButton {
        id: String,
        label: String,
    },
    Continue {
        message: String,
    },
    CompleteTodo {
        bot: String,
        item: u32,
        revision: String,
    },
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ChartStyle {
    #[default]
    Bar,
    Line,
}

const fn unit_step() -> f64 {
    1.0
}

impl Widget {
    pub(crate) fn control(&self) -> Option<(&str, Value)> {
        match self {
            Self::Slider { id, value, .. } | Self::NumberInput { id, value, .. } => {
                Some((id, (*value).into()))
            }
            Self::Select { id, value, .. }
            | Self::Tabs { id, value, .. }
            | Self::TextInput { id, value, .. } => Some((id, value.clone().into())),
            Self::Toggle { id, value, .. } => Some((id, (*value).into())),
            _ => None,
        }
    }

    pub(crate) fn accepts(&self, value: &Value) -> bool {
        match self {
            Self::Slider { min, max, step, .. } => value.as_f64().is_some_and(|n| {
                let index = (n - min) / step;
                (*min..=*max).contains(&n) && (index - index.round()).abs() < 0.000_001
            }),
            Self::NumberInput { min, max, .. } => value.as_f64().is_some_and(|n| {
                n.abs() <= 1.0e12 && min.is_none_or(|m| n >= m) && max.is_none_or(|m| n <= m)
            }),
            Self::Select { options, .. } | Self::Tabs { options, .. } => value
                .as_str()
                .is_some_and(|s| options.iter().any(|v| v == s)),
            Self::TextInput { .. } => value.as_str().is_some_and(|s| s.len() <= 2048),
            Self::Toggle { .. } => value.is_boolean(),
            _ => false,
        }
    }
}
