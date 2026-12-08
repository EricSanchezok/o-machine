// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Strongly typed `browser.*` Control Plane extension trait for [`sdk::OMachineClient`],
//! sharing exact [`crate::contract`] request and response DTOs with [`crate::BrowserManager`].

use proto::Value;
use sdk::{GatewayError, OMachineClient};
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::contract::{
    BROWSER_CONTROL_NAMESPACE, BrowserHandoffControlRequest, BrowserProfileListReport,
    BrowserProfileRequest, BrowserProfileSummary, BrowserStateDeleteRequest,
    BrowserStateListReport, BrowserStateRequest, BrowserStatusReport, BrowserTabCloseReport,
    BrowserTabCloseRequest, BrowserTabInputRequest, BrowserTabListReport, BrowserTabListRequest,
    CONTROL_CREDENTIAL_DELETE, CONTROL_CREDENTIAL_LIST, CONTROL_CREDENTIAL_SET,
    CONTROL_HANDOFF_PAUSE, CONTROL_HANDOFF_RESUME, CONTROL_PROFILE_CREATE, CONTROL_PROFILE_DELETE,
    CONTROL_PROFILE_LIST, CONTROL_STATE_DELETE, CONTROL_STATE_LIST, CONTROL_STATE_LOAD,
    CONTROL_STATE_SAVE, CONTROL_STATUS, CONTROL_TAB_CLOSE, CONTROL_TAB_INPUT, CONTROL_TAB_LIST,
    CredentialDeleteRequest, CredentialListReport, CredentialSetRequest, CredentialSummary,
};

/// Typed `browser.*` Control Plane operations mounted on [`OMachineClient`].
#[allow(async_fn_in_trait)]
pub trait BrowserControlClient {
    /// Fetches live browser backend health, profiles, instances, tabs, and vault summary (`"browser.status"`).
    async fn browser_status(&self) -> sdk::Result<BrowserStatusReport>;

    /// Lists persistent named Chromium profiles (`"browser.profile.list"`).
    async fn browser_profile_list(&self) -> sdk::Result<BrowserProfileListReport>;

    /// Creates a persistent named Chromium profile (`"browser.profile.create"`).
    async fn browser_profile_create(
        &self,
        req: &BrowserProfileRequest,
    ) -> sdk::Result<BrowserProfileSummary>;

    /// Deletes a persistent named Chromium profile (`"browser.profile.delete"`).
    async fn browser_profile_delete(&self, req: &BrowserProfileRequest) -> sdk::Result<Value>;

    /// Lists open browser tabs (`"browser.tab.list"`).
    async fn browser_tab_list(
        &self,
        req: &BrowserTabListRequest,
    ) -> sdk::Result<BrowserTabListReport>;

    /// Closes matching browser tabs (`"browser.tab.close"`).
    async fn browser_tab_close(
        &self,
        req: &BrowserTabCloseRequest,
    ) -> sdk::Result<BrowserTabCloseReport>;

    /// Sends direct operator mouse/keyboard input to a tab (`"browser.tab.input"`).
    async fn browser_tab_input(&self, req: &BrowserTabInputRequest) -> sdk::Result<Value>;

    /// Pauses a tab for manual human takeover (`"browser.handoff.pause"`).
    async fn browser_handoff_pause(&self, req: &BrowserHandoffControlRequest)
    -> sdk::Result<Value>;

    /// Resumes agent automation on a paused tab (`"browser.handoff.resume"`).
    async fn browser_handoff_resume(
        &self,
        req: &BrowserHandoffControlRequest,
    ) -> sdk::Result<Value>;

    /// Lists encrypted saved browser states (`"browser.state.list"`).
    async fn browser_state_list(&self) -> sdk::Result<BrowserStateListReport>;

    /// Saves encrypted cookies and storage from a tab (`"browser.state.save"`).
    async fn browser_state_save(&self, req: &BrowserStateRequest) -> sdk::Result<Value>;

    /// Restores an encrypted saved state into a tab (`"browser.state.load"`).
    async fn browser_state_load(&self, req: &BrowserStateRequest) -> sdk::Result<Value>;

    /// Deletes an encrypted saved state (`"browser.state.delete"`).
    async fn browser_state_delete(&self, req: &BrowserStateDeleteRequest) -> sdk::Result<Value>;

    /// Lists redacted credential metadata from the vault (`"browser.credential.list"`).
    async fn browser_credential_list(&self) -> sdk::Result<CredentialListReport>;

    /// Upserts a domain-bound credential into the encrypted vault (`"browser.credential.set"`).
    async fn browser_credential_set(
        &self,
        req: &CredentialSetRequest,
    ) -> sdk::Result<CredentialSummary>;

    /// Removes a credential from the encrypted vault (`"browser.credential.delete"`).
    async fn browser_credential_delete(&self, req: &CredentialDeleteRequest) -> sdk::Result<Value>;
}

impl BrowserControlClient for OMachineClient {
    async fn browser_status(&self) -> sdk::Result<BrowserStatusReport> {
        call_control(self, CONTROL_STATUS, json!({})).await
    }

    async fn browser_profile_list(&self) -> sdk::Result<BrowserProfileListReport> {
        call_control(self, CONTROL_PROFILE_LIST, json!({})).await
    }

    async fn browser_profile_create(
        &self,
        req: &BrowserProfileRequest,
    ) -> sdk::Result<BrowserProfileSummary> {
        call_control_req(self, CONTROL_PROFILE_CREATE, req).await
    }

    async fn browser_profile_delete(&self, req: &BrowserProfileRequest) -> sdk::Result<Value> {
        call_control_req(self, CONTROL_PROFILE_DELETE, req).await
    }

    async fn browser_tab_list(
        &self,
        req: &BrowserTabListRequest,
    ) -> sdk::Result<BrowserTabListReport> {
        call_control_req(self, CONTROL_TAB_LIST, req).await
    }

    async fn browser_tab_close(
        &self,
        req: &BrowserTabCloseRequest,
    ) -> sdk::Result<BrowserTabCloseReport> {
        call_control_req(self, CONTROL_TAB_CLOSE, req).await
    }

    async fn browser_tab_input(&self, req: &BrowserTabInputRequest) -> sdk::Result<Value> {
        call_control_req(self, CONTROL_TAB_INPUT, req).await
    }

    async fn browser_handoff_pause(
        &self,
        req: &BrowserHandoffControlRequest,
    ) -> sdk::Result<Value> {
        call_control_req(self, CONTROL_HANDOFF_PAUSE, req).await
    }

    async fn browser_handoff_resume(
        &self,
        req: &BrowserHandoffControlRequest,
    ) -> sdk::Result<Value> {
        call_control_req(self, CONTROL_HANDOFF_RESUME, req).await
    }

    async fn browser_state_list(&self) -> sdk::Result<BrowserStateListReport> {
        call_control(self, CONTROL_STATE_LIST, json!({})).await
    }

    async fn browser_state_save(&self, req: &BrowserStateRequest) -> sdk::Result<Value> {
        call_control_req(self, CONTROL_STATE_SAVE, req).await
    }

    async fn browser_state_load(&self, req: &BrowserStateRequest) -> sdk::Result<Value> {
        call_control_req(self, CONTROL_STATE_LOAD, req).await
    }

    async fn browser_state_delete(&self, req: &BrowserStateDeleteRequest) -> sdk::Result<Value> {
        call_control_req(self, CONTROL_STATE_DELETE, req).await
    }

    async fn browser_credential_list(&self) -> sdk::Result<CredentialListReport> {
        call_control(self, CONTROL_CREDENTIAL_LIST, json!({})).await
    }

    async fn browser_credential_set(
        &self,
        req: &CredentialSetRequest,
    ) -> sdk::Result<CredentialSummary> {
        call_control_req(self, CONTROL_CREDENTIAL_SET, req).await
    }

    async fn browser_credential_delete(&self, req: &CredentialDeleteRequest) -> sdk::Result<Value> {
        call_control_req(self, CONTROL_CREDENTIAL_DELETE, req).await
    }
}

async fn call_control<T: DeserializeOwned>(
    client: &OMachineClient,
    action: &str,
    body: Value,
) -> sdk::Result<T> {
    let op = format!("{BROWSER_CONTROL_NAMESPACE}.{action}");
    let payload = client.control_ok(&op, body).await?;
    serde_json::from_value(payload)
        .map_err(|err| GatewayError::Codec(format!("decode '{op}' response failed: {err}")))
}

async fn call_control_req<Req: serde::Serialize, Res: DeserializeOwned>(
    client: &OMachineClient,
    action: &str,
    req: &Req,
) -> sdk::Result<Res> {
    let op = format!("{BROWSER_CONTROL_NAMESPACE}.{action}");
    let body = serde_json::to_value(req)
        .map_err(|err| GatewayError::Codec(format!("serialize '{op}' request failed: {err}")))?;
    call_control(client, action, body).await
}
