// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `PinchTab` single-action receipts and side-effect-free page waits.
//! See the upstream dispatch contract and alternatives in ADR 0086.

use std::time::Duration;

use proto::Value;
use reqwest::Method;
use sdk::CancelToken;
use serde_json::json;

use super::{PinchTabBackend, url_query_value, url_segment};
use crate::backend::{ActionEffect, BrowserBackend};
use crate::contract::{ActStep, BrowserError, Result};

const DEFAULT_CONDITION_TIMEOUT_MS: u64 = 15_000;
const MAX_WAIT_MS: u64 = 30_000;

// PinchTab decodes integral CSS pixels. Round fractional wheel deltas before JSON encoding.
#[allow(clippy::cast_possible_truncation)]
fn wheel_pixels(delta: Option<f64>) -> i32 {
    delta.unwrap_or_default().round() as i32
}

pub(super) fn element_action(
    kind: &str,
    target_ref: Option<&str>,
    selector: Option<&str>,
) -> Value {
    let mut action = json!({ "kind": kind });
    if let Some(reference) = target_ref {
        action["ref"] = json!(reference);
    }
    if let Some(selector) = selector {
        action["selector"] = json!(selector);
    }
    action
}

pub(super) fn fill_action(target_ref: Option<&str>, selector: Option<&str>, text: &str) -> Value {
    let mut action = element_action("fill", target_ref, selector);
    action["text"] = json!(text);
    action
}

pub(super) fn input_payload(step: &ActStep) -> Result<Value> {
    let payload = match step {
        ActStep::Click { r#ref, selector }
        | ActStep::Dblclick { r#ref, selector }
        | ActStep::Hover { r#ref, selector }
        | ActStep::Focus { r#ref, selector }
        | ActStep::Check { r#ref, selector }
        | ActStep::Uncheck { r#ref, selector } => {
            let mut input = element_action(step.operation(), r#ref.as_deref(), selector.as_deref());
            // PinchTab 0.15.2 guarantees a single DOM activation only on this path.
            // The same flag on fill would press Enter.
            if matches!(step, ActStep::Click { .. }) {
                input["submit"] = json!(true);
            }
            input
        }
        ActStep::Select {
            r#ref,
            selector,
            value,
        } => {
            let mut select = element_action("select", r#ref.as_deref(), selector.as_deref());
            select["value"] = json!(value);
            select
        }
        ActStep::Fill {
            r#ref,
            selector,
            text,
        } => fill_action(r#ref.as_deref(), selector.as_deref(), text),
        ActStep::Press {
            key,
            r#ref,
            selector,
        } => {
            let mut input = element_action("press", r#ref.as_deref(), selector.as_deref());
            input["key"] = json!(key);
            input
        }
        ActStep::Scroll {
            r#ref,
            delta_x,
            delta_y,
        } => {
            json!({ "kind": "scroll", "ref": r#ref, "scrollX": delta_x, "scrollY": delta_y })
        }
        ActStep::Mouse {
            action,
            x,
            y,
            button,
            delta_x,
            delta_y,
        } => {
            let mut mouse = json!({ "kind": format!("mouse-{action}"), "button": button });
            if let (Some(x), Some(y)) = (x, y) {
                mouse["x"] = json!(x);
                mouse["y"] = json!(y);
            }
            if action == "wheel" {
                mouse["deltaX"] = json!(wheel_pixels(*delta_x));
                mouse["deltaY"] = json!(wheel_pixels(*delta_y));
            }
            mouse
        }
        _ => {
            return Err(BrowserError::InvalidArgument(
                "This step cannot be sent as direct input.".to_owned(),
            ));
        }
    };
    Ok(payload)
}

pub(super) fn unconfirmed_action() -> BrowserError {
    BrowserError::Conflict {
        code: "action_unconfirmed".to_owned(),
        message: "The action may have taken effect. Check its result before deciding whether to repeat it.".to_owned(),
    }
}

impl PinchTabBackend {
    // Every input endpoint shares this boundary. Losing the response after
    // dispatch does not tell us whether the browser received the input.
    pub(super) async fn post_input(
        &self,
        path: &str,
        body: Option<Value>,
        cancel: &CancelToken,
    ) -> Result<Value> {
        match self.request_json(Method::POST, path, body, cancel).await {
            Err(BrowserError::Transport(_) | BrowserError::Backend(_)) => Err(unconfirmed_action()),
            outcome => outcome,
        }
    }

    async fn element_property(
        &self,
        tab_id: &str,
        target: &str,
        property: &str,
        cancel: &CancelToken,
    ) -> Result<bool> {
        let path = format!(
            "/tabs/{}/{property}?selector={}",
            url_segment(tab_id),
            url_query_value(target)
        );
        let result = self.request_json(Method::GET, &path, None, cancel).await?;
        result[property].as_bool().ok_or_else(|| {
            BrowserError::Backend("Could not verify the current element state.".to_owned())
        })
    }

    pub(super) async fn post_action(
        &self,
        tab_id: &str,
        payload: Value,
        cancel: &CancelToken,
    ) -> Result<ActionEffect> {
        let path = format!("/tabs/{}/action", url_segment(tab_id));
        let kind = payload["kind"].as_str().unwrap_or_default().to_owned();
        if kind == "click" {
            // DOM activation does not enforce these user-facing preconditions itself.
            let target = payload["ref"]
                .as_str()
                .or_else(|| payload["selector"].as_str())
                .ok_or_else(|| {
                    BrowserError::InvalidArgument("Choose an element to click.".to_owned())
                })?;
            if !self
                .element_property(tab_id, target, "visible", cancel)
                .await?
                || !self
                    .element_property(tab_id, target, "enabled", cancel)
                    .await?
            {
                return Err(BrowserError::Conflict {
                    code: "target_not_interactable".to_owned(),
                    message: "The element is hidden or disabled. No click was sent. Inspect the page or wait until it is ready.".to_owned(),
                });
            }
        }
        let receipt = self.post_input(&path, Some(payload), cancel).await?;
        action_effect(&kind, &receipt)
    }

    pub(super) async fn wait_for_page(
        &self,
        tab_id: &str,
        ms: Option<u64>,
        selector: Option<&str>,
        text: Option<&str>,
        url: Option<&str>,
        cancel: &CancelToken,
    ) -> Result<ActionEffect> {
        if selector.is_none() && text.is_none() && url.is_none() {
            let delay = Duration::from_millis(ms.unwrap_or(500).min(MAX_WAIT_MS));
            return tokio::select! {
                () = cancel.cancelled() => Err(BrowserError::Cancelled),
                () = tokio::time::sleep(delay) => Ok(ActionEffect::Completed),
            };
        }
        let timeout_ms = ms.unwrap_or(DEFAULT_CONDITION_TIMEOUT_MS).min(MAX_WAIT_MS);
        let timeout = Duration::from_millis(timeout_ms);
        let observe = async {
            if let Some(needle) = text {
                let path = format!("/tabs/{}/wait", url_segment(tab_id));
                let condition = json!({ "text": needle, "timeout": timeout_ms });
                let receipt = self
                    .request_json(Method::POST, &path, Some(condition), cancel)
                    .await?;
                return receipt["waited"]
                    .as_bool()
                    .ok_or_else(|| BrowserError::Backend("Missing wait result.".to_owned()));
            }
            // /wait treats URLs as globs and accepts hidden nodes. Observe the literal
            // URL or rendered element without replacing the caller's snapshot refs.
            loop {
                let matched = if let Some(target) = selector {
                    match self
                        .element_property(tab_id, target, "visible", cancel)
                        .await
                    {
                        Err(BrowserError::NotFound(_)) => false,
                        result => result?,
                    }
                } else {
                    self.tab_url(tab_id, cancel)
                        .await?
                        .contains(url.unwrap_or_default())
                };
                if matched {
                    return Ok(true);
                }
                tokio::time::sleep(Duration::from_millis(125)).await;
            }
        };
        let matched = tokio::select! {
            () = cancel.cancelled() => return Err(BrowserError::Cancelled),
            result = tokio::time::timeout(timeout, observe) => result.unwrap_or(Ok(false))?,
        };
        if !matched {
            return Err(BrowserError::Conflict {
                code: "wait_timeout".to_owned(),
                message: format!(
                    "The requested page condition was not observed within {timeout_ms} ms."
                ),
            });
        }
        Ok(ActionEffect::Completed)
    }
}

fn action_effect(kind: &str, receipt: &Value) -> Result<ActionEffect> {
    let result = &receipt["result"];
    if receipt["success"] != true
        || receipt.get("recovery").is_some()
        || !result.is_object()
        || result.get("warning").is_some()
    {
        return Err(unconfirmed_action());
    }
    // Each action has its own positive acknowledgment. A 2xx response alone is not one.
    let confirmed = match kind {
        "click" => return click_effect(result),
        "dblclick" => result["doubleclicked"] == true,
        "hover" => result["hovered"] == true,
        "focus" => result["focused"] == true,
        "fill" => result["filled"] == true,
        "keyboard-type" => result["typed"] == true,
        "keyboard-inserttext" => result["inserted"] == true,
        "press" => result["pressed"].is_string(),
        "select" => result["selected"].is_string(),
        "check" | "uncheck" => result["verified"] == true && result["checked"] == (kind == "check"),
        "scroll" => result["scrolled"] == true,
        "mouse-move" => result["moved"] == true,
        "mouse-down" => result["down"] == true,
        "mouse-up" => result["up"] == true,
        "mouse-wheel" => result["wheel"] == true,
        _ => false,
    };
    if confirmed {
        Ok(ActionEffect::Completed)
    } else {
        Err(unconfirmed_action())
    }
}

fn click_effect(result: &Value) -> Result<ActionEffect> {
    // A timed-out click can return success=true and even a new URL. Only an explicit
    // acknowledgment is evidence of dispatch, never evidence that a transaction succeeded.
    let state = &result["postState"];
    if result["clicked"] != true
        || state["dispatch"] != "acknowledged"
        || state["actionTimedOut"] != false
    {
        return Err(unconfirmed_action());
    }
    match (state["status"].as_str(), state["signal"].as_str()) {
        (Some("succeeded"), Some("url_changed")) => Ok(ActionEffect::Navigated),
        (Some("succeeded"), Some("dialog_closed"))
        | (Some("pending"), Some("no_terminal_change")) => Ok(ActionEffect::ClickDispatched),
        _ => Err(unconfirmed_action()),
    }
}
