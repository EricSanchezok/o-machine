// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Local interaction is a transition from a saved choice set to a native view.
//! No network or service handles enter a transition.

mod resources;
mod session;
pub use resources::PreparedAnswer;
pub use session::{AnswerRequest, AnswerSession, Transition};

use crate::contract::{AnswerError, AnswerResult, Widget};
#[cfg(feature = "sandbox")]
use crate::javascript::calculate;
use crate::projection::{self, Purpose};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Upper bound for one serialized choice set, including local program memory.
pub const MAX_CHOICES_BYTES: usize = 32 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Choices {
    state: Value,
    memory: Value,
    revision: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Interaction {
    Change { id: String, value: Value },
    Press { id: String },
    Reset,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ResetState {
    Hidden,
    Initial,
    Modified,
}

#[derive(Serialize)]
pub struct AnswerView {
    pub revision: String,
    pub reset: ResetState,
    pub elements: Vec<Value>,
    pub images: std::collections::BTreeMap<String, String>,
}

impl PreparedAnswer {
    /// All effects are confined to a working copy. Failed programs, stale controls
    /// and oversized views never replace the last successful state.
    pub fn interact(
        &self,
        saved: Option<&Choices>,
        action: Option<&Interaction>,
    ) -> AnswerResult<(AnswerView, Choices)> {
        let initial = || Choices {
            state: self.answer.initial_state().into(),
            memory: json!({}),
            revision: 0,
        };
        let mut next = saved.cloned().unwrap_or_else(initial);
        let mut event = json!({"type":"init","id":""});
        match action {
            Some(Interaction::Reset) => {
                next = initial();
            }
            Some(Interaction::Change { id, value }) => {
                let field = next.state.get_mut(id).ok_or(AnswerError::Stale)?;
                field.clone_from(value);
                event = json!({"type":"change","id":id});
            }
            Some(Interaction::Press { id }) => {
                if !self.answer.widgets().any(
                    |widget| matches!(widget, Widget::LocalButton { id: key, .. } if key == id),
                ) {
                    return Err(AnswerError::Stale);
                }
                event = json!({"type":"press","id":id});
            }
            None => {}
        }
        if action.is_some() {
            next.revision = saved
                .map_or(0, |s| s.revision)
                .checked_add(1)
                .ok_or(AnswerError::Stale)?;
        }
        let reset = self.validate_controls(&mut next.state)?;
        let memory = next.memory.as_object().ok_or(AnswerError::Stale)?;
        let initializing = matches!(action, None | Some(Interaction::Reset)) && memory.is_empty();
        let output = if let Some(source) = self.program.as_deref() {
            let (values, memory) =
                calculate(source, &next.state, &event, &self.data, &next.memory)?;
            next.memory = memory;
            values
        } else {
            json!({})
        };
        if serde_json::to_vec(&next)
            .map_err(|_| AnswerError::Stale)?
            .len()
            > MAX_CHOICES_BYTES
        {
            return Err(AnswerError::Computation);
        }
        let elements = projection::render(
            Purpose::Display,
            &self.answer,
            &next.state,
            &output,
            &self.data,
        )?;
        Ok((
            AnswerView {
                revision: next.revision.to_string(),
                reset: self.reset_state(&next, reset, initializing)?,
                elements,
                // The native bridge already has these immutable previews on updates.
                images: if action.is_none() {
                    self.images.clone()
                } else {
                    std::collections::BTreeMap::new()
                },
            },
            next,
        ))
    }

    /// Validate both restored and incoming values. Compare slider positions
    /// by step, so old 0.1 + 0.2 choices reopen at an exact 0.3 default.
    fn validate_controls(&self, state: &mut Value) -> AnswerResult<ResetState> {
        let fields = state.as_object_mut().ok_or(AnswerError::Stale)?;
        let mut count = 0;
        let mut has_button = false;
        let mut modified = false;
        for widget in self.answer.widgets() {
            let Some((id, default)) = widget.control() else {
                has_button |= matches!(widget, Widget::LocalButton { .. });
                continue;
            };
            count += 1;
            let field = fields.get_mut(id).ok_or(AnswerError::Stale)?;
            if !widget.accepts(field) {
                return Err(AnswerError::Stale);
            }
            if let Some(n) = field.as_f64() {
                *field = match widget {
                    Widget::Slider { step, value, .. } if (n - value).abs() < step / 2.0 => {
                        default.clone()
                    }
                    _ => Value::from(n),
                };
            }
            modified |= *field != default;
        }
        if count != fields.len() {
            return Err(AnswerError::Stale);
        }
        Ok(if modified {
            ResetState::Modified
        } else if count != 0 || has_button {
            ResetState::Initial
        } else {
            ResetState::Hidden
        })
    }

    fn reset_state(
        &self,
        choices: &Choices,
        controls: ResetState,
        initializing: bool,
    ) -> AnswerResult<ResetState> {
        if controls != ResetState::Initial {
            return Ok(controls);
        }
        // Initialization may populate memory without any edit. Cache the
        // baseline per immutable document, never in the persisted choices.
        if initializing {
            let _ = self.initial_memory.set(choices.memory.clone());
            return Ok(ResetState::Initial);
        }
        if self.initial_memory.get().is_none() {
            // Cold open with a saved occurrence. Only pay for the baseline
            // calculation if all control values have already matched.
            let memory = if let Some(source) = &self.program {
                let event = json!({"type":"init","id":""});
                calculate(source, &choices.state, &event, &self.data, &json!({}))?.1
            } else {
                json!({})
            };
            let _ = self.initial_memory.set(memory);
        }
        Ok(if self.initial_memory.get() == Some(&choices.memory) {
            ResetState::Initial
        } else {
            ResetState::Modified
        })
    }
}

// Readers compiled without the interpreter can still display static answers.
#[cfg(not(feature = "sandbox"))]
fn calculate(
    _source: &str,
    _state: &Value,
    _event: &Value,
    _resources: &Value,
    _memory: &Value,
) -> AnswerResult<(Value, Value)> {
    Err(AnswerError::Computation)
}
