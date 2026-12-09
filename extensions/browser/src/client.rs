// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Strongly typed `<namespace>.*` Control Plane client handle backed by [`sdk::OMachineClient`],
//! sharing exact [`crate::contract`] request and response DTOs with [`crate::BrowserManager`].

use proto::Value;
use proto::permissions::is_valid_control_namespace;
use sdk::{GatewayError, OMachineClient};
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::contract::{
    BrowserHandoffControlRequest, BrowserProfileListReport, BrowserProfileRequest,
    BrowserProfileSummary, BrowserStateDeleteRequest, BrowserStateListReport, BrowserStateRequest,
    BrowserStatusReport, BrowserTabCloseReport, BrowserTabCloseRequest, BrowserTabInputRequest,
    BrowserTabListReport, BrowserTabListRequest, CONTROL_CREDENTIAL_DELETE,
    CONTROL_CREDENTIAL_LIST, CONTROL_CREDENTIAL_SET, CONTROL_HANDOFF_PAUSE, CONTROL_HANDOFF_RESUME,
    CONTROL_PROFILE_CREATE, CONTROL_PROFILE_DELETE, CONTROL_PROFILE_LIST, CONTROL_STATE_DELETE,
    CONTROL_STATE_LIST, CONTROL_STATE_LOAD, CONTROL_STATE_SAVE, CONTROL_STATUS, CONTROL_TAB_CLOSE,
    CONTROL_TAB_INPUT, CONTROL_TAB_LIST, CredentialDeleteRequest, CredentialListReport,
    CredentialSetRequest, CredentialSummary, DEFAULT_BROWSER_CONTROL_NAMESPACE,
};

/// Borrowed typed Control Plane client targeting a single browser extension namespace (e.g.
/// `"browser"` or `"browser-macbook"`).
#[derive(Debug, Clone)]
pub struct BrowserControlClient<'a> {
    client: &'a OMachineClient,
    namespace: String,
}

impl<'a> BrowserControlClient<'a> {
    /// Creates a typed client targeting an explicit browser Control Plane `namespace`, validating
    /// syntax and non-reservedness before issuing RPCs.
    pub fn new(client: &'a OMachineClient, namespace: impl Into<String>) -> sdk::Result<Self> {
        let raw = namespace.into();
        let trimmed = raw.trim();
        if !is_valid_control_namespace(trimmed) {
            return Err(GatewayError::InvalidArgument(format!(
                "invalid browser control namespace '{raw}' (must be valid kebab-case and not reserved by the kernel)"
            )));
        }
        Ok(Self {
            client,
            namespace: trimmed.to_owned(),
        })
    }

    /// Creates a typed client targeting the default [`DEFAULT_BROWSER_CONTROL_NAMESPACE`]
    /// (`"browser"`).
    #[must_use]
    pub fn default_namespace(client: &'a OMachineClient) -> Self {
        Self {
            client,
            namespace: DEFAULT_BROWSER_CONTROL_NAMESPACE.to_owned(),
        }
    }

    /// Returns the Control Plane namespace targeted by this handle.
    #[inline]
    #[must_use]
    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    /// Fetches live browser backend health, profiles, instances, tabs, and vault summary (`"<ns>.status"`).
    pub async fn status(&self) -> sdk::Result<BrowserStatusReport> {
        self.call_control(CONTROL_STATUS, json!({})).await
    }

    /// Lists persistent named Chromium profiles (`"<ns>.profile.list"`).
    pub async fn profile_list(&self) -> sdk::Result<BrowserProfileListReport> {
        self.call_control(CONTROL_PROFILE_LIST, json!({})).await
    }

    /// Creates a persistent named Chromium profile (`"<ns>.profile.create"`).
    pub async fn profile_create(
        &self,
        req: &BrowserProfileRequest,
    ) -> sdk::Result<BrowserProfileSummary> {
        self.call_control_req(CONTROL_PROFILE_CREATE, req).await
    }

    /// Deletes a persistent named Chromium profile (`"<ns>.profile.delete"`).
    pub async fn profile_delete(&self, req: &BrowserProfileRequest) -> sdk::Result<Value> {
        self.call_control_req(CONTROL_PROFILE_DELETE, req).await
    }

    /// Lists open browser tabs (`"<ns>.tab.list"`).
    pub async fn tab_list(&self, req: &BrowserTabListRequest) -> sdk::Result<BrowserTabListReport> {
        self.call_control_req(CONTROL_TAB_LIST, req).await
    }

    /// Closes matching browser tabs (`"<ns>.tab.close"`).
    pub async fn tab_close(
        &self,
        req: &BrowserTabCloseRequest,
    ) -> sdk::Result<BrowserTabCloseReport> {
        self.call_control_req(CONTROL_TAB_CLOSE, req).await
    }

    /// Sends direct operator mouse/keyboard input to a tab (`"<ns>.tab.input"`).
    pub async fn tab_input(&self, req: &BrowserTabInputRequest) -> sdk::Result<Value> {
        self.call_control_req(CONTROL_TAB_INPUT, req).await
    }

    /// Pauses a tab for manual human takeover (`"<ns>.handoff.pause"`).
    pub async fn handoff_pause(&self, req: &BrowserHandoffControlRequest) -> sdk::Result<Value> {
        self.call_control_req(CONTROL_HANDOFF_PAUSE, req).await
    }

    /// Resumes agent automation on a paused tab (`"<ns>.handoff.resume"`).
    pub async fn handoff_resume(&self, req: &BrowserHandoffControlRequest) -> sdk::Result<Value> {
        self.call_control_req(CONTROL_HANDOFF_RESUME, req).await
    }

    /// Lists encrypted saved browser states (`"<ns>.state.list"`).
    pub async fn state_list(&self) -> sdk::Result<BrowserStateListReport> {
        self.call_control(CONTROL_STATE_LIST, json!({})).await
    }

    /// Saves encrypted cookies and storage from a tab (`"<ns>.state.save"`).
    pub async fn state_save(&self, req: &BrowserStateRequest) -> sdk::Result<Value> {
        self.call_control_req(CONTROL_STATE_SAVE, req).await
    }

    /// Restores an encrypted saved state into a tab (`"<ns>.state.load"`).
    pub async fn state_load(&self, req: &BrowserStateRequest) -> sdk::Result<Value> {
        self.call_control_req(CONTROL_STATE_LOAD, req).await
    }

    /// Deletes an encrypted saved state (`"<ns>.state.delete"`).
    pub async fn state_delete(&self, req: &BrowserStateDeleteRequest) -> sdk::Result<Value> {
        self.call_control_req(CONTROL_STATE_DELETE, req).await
    }

    /// Lists redacted credential metadata from the vault (`"<ns>.credential.list"`).
    pub async fn credential_list(&self) -> sdk::Result<CredentialListReport> {
        self.call_control(CONTROL_CREDENTIAL_LIST, json!({})).await
    }

    /// Upserts a domain-bound credential into the encrypted vault (`"<ns>.credential.set"`).
    pub async fn credential_set(
        &self,
        req: &CredentialSetRequest,
    ) -> sdk::Result<CredentialSummary> {
        self.call_control_req(CONTROL_CREDENTIAL_SET, req).await
    }

    /// Removes a credential from the encrypted vault (`"<ns>.credential.delete"`).
    pub async fn credential_delete(&self, req: &CredentialDeleteRequest) -> sdk::Result<Value> {
        self.call_control_req(CONTROL_CREDENTIAL_DELETE, req).await
    }

    async fn call_control<T: DeserializeOwned>(&self, action: &str, body: Value) -> sdk::Result<T> {
        let op = format!("{}.{action}", self.namespace);
        let payload = self.client.control_ok(&op, body).await?;
        serde_json::from_value(payload)
            .map_err(|err| GatewayError::Codec(format!("decode '{op}' response failed: {err}")))
    }

    async fn call_control_req<Req: serde::Serialize, Res: DeserializeOwned>(
        &self,
        action: &str,
        req: &Req,
    ) -> sdk::Result<Res> {
        let op = format!("{}.{action}", self.namespace);
        let body = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!("serialize '{op}' request failed: {err}"))
        })?;
        self.call_control(action, body).await
    }
}
