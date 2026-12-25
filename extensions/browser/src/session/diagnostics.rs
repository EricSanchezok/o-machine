// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Only expose request metadata that is useful for following page activity.

use proto::{Actor, Value};
use sdk::CancelToken;
use serde_json::json;
use url::Url;

use super::SessionManager;
use crate::contract::{BrowserError, InspectKind, InspectRequest, InspectResponse, Result};

impl SessionManager {
    /// Implements `browser__inspect`.
    pub async fn inspect(
        &self,
        actor: &Actor,
        req: InspectRequest,
        cancel: &CancelToken,
    ) -> Result<InspectResponse> {
        if cancel.is_cancelled() {
            return Err(BrowserError::Cancelled);
        }
        if req.kind == InspectKind::Eval && !self.config.allow_eval {
            return Err(BrowserError::Forbidden(
                "inspect(kind='eval') is disabled on this browser node".to_owned(),
            ));
        }
        if req.kind == InspectKind::Eval
            && req.expr.as_deref().map(str::trim).is_none_or(str::is_empty)
        {
            return Err(BrowserError::InvalidArgument(
                "inspect(kind='eval') requires a non-empty 'expr'".to_owned(),
            ));
        }

        let owner = actor.label();
        let tab_id = self.resolve_owned_tab_id(&owner, req.tab.as_deref())?;
        let locked = self.lock_tab(&tab_id, Some(&owner), cancel).await?;
        if req.kind == InspectKind::Eval {
            locked.tab.require_active()?;
        }

        let mut data = self
            .backend
            .inspect(&tab_id, req.kind, req.expr.as_deref(), cancel)
            .await?;

        match req.kind {
            InspectKind::Network => data = network_summary(&data, req.filter.as_deref()),
            InspectKind::Console | InspectKind::Errors => {
                let key = if req.kind == InspectKind::Console {
                    "console"
                } else {
                    "errors"
                };
                if let Some(filter) = req.filter.as_deref()
                    && let Some(entries) = data[key].as_array_mut()
                {
                    entries.retain(|entry| {
                        entry["message"]
                            .as_str()
                            .is_some_and(|message| message.contains(filter))
                    });
                }
            }
            InspectKind::Eval => {}
        }
        Ok(InspectResponse {
            tab_id,
            kind: req.kind,
            data,
        })
    }
}

// Cookies, headers, query values and form bodies can carry credentials. Select safe fields
// rather than trying to enumerate every header or vendor-specific spelling to redact.
fn network_summary(data: &Value, filter: Option<&str>) -> Value {
    let mut entries = Vec::new();
    for request in data["entries"].as_array().into_iter().flatten() {
        let Some(url) = request["url"].as_str().and_then(|raw| Url::parse(raw).ok()) else {
            continue;
        };
        let address = match url.scheme() {
            "http" | "https" | "ws" | "wss" => {
                format!("{}{}", url.origin().ascii_serialization(), url.path())
            }
            scheme => format!("{scheme}:"),
        };
        if filter.is_some_and(|fragment| !address.contains(fragment)) {
            continue;
        }
        let mut entry = json!({ "url": address });
        for key in [
            "method",
            "status",
            "resourceType",
            "mimeType",
            "startTime",
            "duration",
            "size",
            "finished",
            "failed",
        ] {
            if let Some(value) = request.get(key) {
                entry[key] = value.clone();
            }
        }
        entries.push(entry);
    }
    json!({ "count": entries.len(), "entries": entries })
}
