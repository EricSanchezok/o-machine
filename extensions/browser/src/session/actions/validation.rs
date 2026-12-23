// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Check the entire request before an earlier step can have an effect.

use proto::BlobId;

use super::OwnedTab;
use crate::contract::{ActStep, BrowserError, Result, validate_identifier};
use crate::layout::sanitize_upload_filename;

#[derive(Clone, Copy)]
pub(super) enum Caller {
    Bot { can_upload: bool },
    Operator,
}

fn invalid(message: &str) -> BrowserError {
    BrowserError::InvalidArgument(message.to_owned())
}

impl ActStep {
    fn validate(&self, tab: &OwnedTab, caller: Caller) -> Result<()> {
        let (reference, selector, required) = match self {
            Self::Click { r#ref, selector }
            | Self::Dblclick { r#ref, selector }
            | Self::Hover { r#ref, selector }
            | Self::Focus { r#ref, selector }
            | Self::Fill {
                r#ref, selector, ..
            }
            | Self::Select {
                r#ref, selector, ..
            }
            | Self::Check { r#ref, selector }
            | Self::Uncheck { r#ref, selector } => (r#ref, selector.as_deref(), true),
            Self::FillSecret {
                r#ref,
                selector,
                credential,
                ..
            } => {
                if matches!(caller, Caller::Operator) {
                    return Err(invalid("Operator input cannot use stored credentials."));
                }
                if tab.instance_key.is_shared_pool() {
                    return Err(BrowserError::Forbidden(
                        "Use a named profile or isolated tab for stored credentials.".to_owned(),
                    ));
                }
                validate_identifier(credential, "credential")
                    .map_err(|_| invalid("Use an existing credential handle."))?;
                (r#ref, selector.as_deref(), true)
            }
            Self::Type {
                r#ref,
                selector,
                text,
            }
            | Self::InsertText {
                r#ref,
                selector,
                text,
            } => {
                if text.is_empty() {
                    return Err(invalid("Provide text to enter. Use fill to clear a field."));
                }
                (r#ref, selector.as_deref(), false)
            }
            Self::Press {
                key,
                r#ref,
                selector,
            } => {
                if key.is_empty() {
                    return Err(invalid("Supply a key such as Enter."));
                }
                (r#ref, selector.as_deref(), false)
            }
            Self::Scroll {
                r#ref,
                delta_x,
                delta_y,
            } => {
                if r#ref.is_none() && *delta_x == 0 && *delta_y == 0 {
                    return Err(invalid("Supply a nonzero scroll delta or an element ref."));
                }
                (r#ref, None, false)
            }
            Self::Back | Self::Forward | Self::Dialog { .. } => return Ok(()),
            Self::UploadBlob {
                blob_id,
                selector,
                filename,
                ..
            } => {
                return validate_upload(caller, blob_id, selector, filename.as_deref());
            }
            Self::Wait {
                selector,
                text,
                url,
                ..
            } => {
                return validate_wait(selector.as_deref(), text.as_deref(), url.as_deref());
            }
            Self::Mouse {
                action,
                x,
                y,
                delta_x,
                delta_y,
                ..
            } => {
                return validate_pointer(action, *x, *y, *delta_x, *delta_y);
            }
        };
        validate_target(reference.as_deref(), selector, required, tab.refs_current)
    }
}

fn validate_upload(
    caller: Caller,
    blob_id: &str,
    selector: &str,
    filename: Option<&str>,
) -> Result<()> {
    if matches!(caller, Caller::Operator) {
        return Err(invalid("Operator input cannot upload a blob."));
    }
    BlobId::new(blob_id).map_err(|_| invalid("Use a valid blob_id."))?;
    if let Some(name) = filename {
        sanitize_upload_filename(name)
            .map_err(|_| invalid("Use a plain filename without a path."))?;
    }
    if selector.trim().is_empty() {
        return Err(invalid("Supply the file input selector."));
    }
    if matches!(caller, Caller::Bot { can_upload: false }) {
        return Err(invalid("Blob storage is unavailable for this request."));
    }
    Ok(())
}

fn validate_wait(selector: Option<&str>, text: Option<&str>, url: Option<&str>) -> Result<()> {
    let mut conditions = [selector, text, url].into_iter().flatten();
    if conditions.next().is_some_and(|s| s.trim().is_empty()) || conditions.next().is_some() {
        return Err(invalid(
            "Wait for one nonempty selector, text or URL substring, or use ms alone.",
        ));
    }
    Ok(())
}

fn validate_pointer(
    action: &str,
    x: Option<f64>,
    y: Option<f64>,
    delta_x: Option<f64>,
    delta_y: Option<f64>,
) -> Result<()> {
    if !matches!(action, "move" | "down" | "up" | "wheel") {
        return Err(invalid("Use move, down, up or wheel."));
    }
    if x.is_some() != y.is_some()
        || (action == "move" && x.is_none())
        || [x, y]
            .into_iter()
            .flatten()
            .any(|c| !c.is_finite() || c < 0.0)
    {
        return Err(invalid("Supply both x and y in nonnegative CSS pixels."));
    }
    if action == "wheel"
        && ![delta_x, delta_y]
            .into_iter()
            .flatten()
            .any(|d| d.round() != 0.0)
    {
        return Err(invalid("Supply a nonzero wheel delta."));
    }
    Ok(())
}

fn validate_target(
    reference: Option<&str>,
    selector: Option<&str>,
    required: bool,
    refs_current: bool,
) -> Result<()> {
    if (required && reference.is_none() && selector.is_none())
        || (reference.is_some() && selector.is_some())
        || selector.is_some_and(|s| s.trim().is_empty())
    {
        return Err(invalid("Choose one element using either ref or selector."));
    }
    if let Some(reference) = reference {
        if !reference
            .strip_prefix('e')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        {
            return Err(invalid(
                "Use an element ref such as e4 from the current snapshot.",
            ));
        }
        if !refs_current {
            return Err(BrowserError::Conflict {
                code: "stale_snapshot".to_owned(),
                message: "Take an interactive snapshot of this tab and use its current refs."
                    .to_owned(),
            });
        }
    }
    Ok(())
}

pub(super) fn validate_steps(steps: &[ActStep], tab: &OwnedTab, caller: Caller) -> Result<()> {
    if steps.is_empty() {
        return Err(BrowserError::InvalidArgument(
            "Provide at least one step.".to_owned(),
        ));
    }
    for (index, step) in steps.iter().enumerate() {
        if let Err(error) = step.validate(tab, caller) {
            let describe = |reason: &str| {
                format!(
                    "steps[{index}] ({}) is invalid. {reason} No steps ran.",
                    step.operation()
                )
            };
            return Err(match error {
                BrowserError::Forbidden(reason) => BrowserError::Forbidden(describe(&reason)),
                BrowserError::Conflict { code, message } => BrowserError::Conflict {
                    code,
                    message: describe(&message),
                },
                BrowserError::InvalidArgument(reason) => {
                    BrowserError::InvalidArgument(describe(&reason))
                }
                other => other,
            });
        }
    }
    Ok(())
}
