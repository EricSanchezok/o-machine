// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Headless OAuth 2.1 PKCE authorization flow registry (`mcp.auth.begin` / `mcp.auth.complete`)
//! driving `rmcp::transport::auth::{AuthorizationManager, AuthorizationRequest, AuthorizationSession}`
//! with server-side PKCE `code_verifier` custody, CSRF `state` + RFC 9207 `iss` verification,
//! and atomic `0600` credential persistence.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Arc;

use rand::Rng as _;
use rmcp::transport::auth::{
    AuthorizationManager, AuthorizationRequest, AuthorizationSession, OAuthClientConfig,
};
use tokio::sync::{Mutex, mpsc};
use url::Url;

use crate::contract::{
    McpAuthBeginRequest, McpAuthBeginResult, McpError, McpOAuthSpec, McpServerSpec,
    McpTransportSpec, Result,
};
use crate::vault::{McpHostCredentialStore, McpSecretVault};

/// Time-to-live of a pending server-side OAuth PKCE session (`10` minutes).
pub(crate) const AUTH_SESSION_TTL_SECS: u64 = 600;
const AUTH_SESSION_TTL_MS: i64 = 600_000;
const CLIENT_NAME: &str = "O-Machine";

struct PendingAuthEntry {
    auth_id: String,
    session: AuthorizationSession,
    expires_at_ms: i64,
}

/// In-memory single-use PKCE session registry (PKCE `code_verifier` never leaves the server).
#[derive(Default)]
pub(crate) struct PendingAuthRegistry {
    sessions: Mutex<HashMap<String, PendingAuthEntry>>,
}

impl PendingAuthRegistry {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Discovers OAuth metadata, registers/configures the client (Pre-registered -> CIMD -> DCR),
    /// mints a single-use `auth_id`, and returns the browser `authorize_url`.
    pub(crate) async fn begin_authorization(
        &self,
        spec: &McpServerSpec,
        req: &McpAuthBeginRequest,
        cached_challenge: Option<&str>,
        vault: &Arc<McpSecretVault>,
        on_invalid_grant: Option<mpsc::UnboundedSender<String>>,
        now_ms: i64,
    ) -> Result<McpAuthBeginResult> {
        let McpTransportSpec::Http {
            url,
            oauth,
            allow_private_oauth_addresses,
            ..
        } = &spec.transport
        else {
            return Err(McpError::InvalidArgument(format!(
                "MCP server '{}' uses stdio transport and does not support OAuth",
                spec.name
            )));
        };

        validate_redirect_uri(&req.redirect_uri)?;
        let secrets = vault.load_secrets(&spec.name).await?;
        let cred_store = vault.oauth_credential_store(&spec.name, on_invalid_grant);

        let mut manager = build_auth_manager(
            url,
            oauth.as_ref(),
            *allow_private_oauth_addresses,
            cred_store,
        )
        .await?;

        let resolution = manager
            .resolve_metadata_from_challenge(cached_challenge)
            .await
            .map_err(|err| McpError::OAuth(format!("OAuth metadata discovery failed: {err}")))?;
        manager.set_metadata(resolution.metadata);

        let auth_req = build_authorization_request(
            req,
            oauth.as_ref(),
            secrets.oauth_client_secret.as_deref(),
            cached_challenge,
        );
        let session = AuthorizationSession::new(manager, auth_req)
            .await
            .map_err(|(_, err)| {
                McpError::OAuth(format!(
                    "failed to start OAuth authorization session: {err}"
                ))
            })?;

        let authorize_url = session.get_authorization_url().to_owned();
        let scopes = extract_scopes_from_authorize_url(&authorize_url);
        let auth_id = mint_auth_id();
        let expires_at_ms = now_ms.saturating_add(AUTH_SESSION_TTL_MS);

        {
            let mut map = self.sessions.lock().await;
            map.retain(|_, entry| entry.expires_at_ms > now_ms);
            map.insert(
                spec.name.clone(),
                PendingAuthEntry {
                    auth_id: auth_id.clone(),
                    session,
                    expires_at_ms,
                },
            );
        }

        Ok(McpAuthBeginResult {
            auth_id,
            authorize_url,
            redirect_uri: req.redirect_uri.clone(),
            expires_in_secs: AUTH_SESSION_TTL_SECS,
            scopes,
        })
    }

    /// Consumes the pending single-use PKCE session for `server_name`, validates `state` +
    /// optional RFC 9207 `iss`, exchanges `code` + `code_verifier`, and persists `0600` tokens.
    pub(crate) async fn complete_authorization(
        &self,
        server_name: &str,
        auth_id: &str,
        callback_url: &str,
        now_ms: i64,
    ) -> Result<()> {
        let entry = {
            let mut map = self.sessions.lock().await;
            map.retain(|_, e| e.expires_at_ms > now_ms);
            match map.get(server_name) {
                Some(e) if e.auth_id == auth_id => map.remove(server_name),
                Some(_) => {
                    return Err(McpError::OAuth(format!(
                        "OAuth session mismatch for '{server_name}'; restart with `om mcp auth {server_name}`"
                    )));
                }
                None => {
                    return Err(McpError::OAuth(format!(
                        "no active or unexpired OAuth session for '{server_name}'; restart with `om mcp auth {server_name}`"
                    )));
                }
            }
        };

        let Some(entry) = entry else {
            return Err(McpError::OAuth(format!(
                "OAuth session for '{server_name}' expired"
            )));
        };

        let _token = entry
            .session
            .handle_callback_url(callback_url)
            .await
            .map_err(|err| McpError::OAuth(format!("OAuth callback exchange failed: {err}")))?;
        Ok(())
    }

    /// Removes any pending OAuth session for `server_name` (called on `delete` or `auth.revoke`).
    pub(crate) async fn clear_pending(&self, server_name: &str) {
        self.sessions.lock().await.remove(server_name);
    }
}

/// Constructs an [`AuthorizationManager`] configured with the server's SSRF policy,
/// host `SecretStore`-backed [`McpHostCredentialStore`], and optional `allow_missing_issuer`.
pub(crate) async fn build_auth_manager(
    server_url: &str,
    oauth: Option<&McpOAuthSpec>,
    allow_private_oauth_addresses: bool,
    cred_store: McpHostCredentialStore,
) -> Result<AuthorizationManager> {
    let mut manager = if allow_private_oauth_addresses {
        AuthorizationManager::new_allowing_private_addresses(server_url).await
    } else {
        AuthorizationManager::new(server_url).await
    }
    .map_err(|err| McpError::OAuth(format!("failed to initialize OAuth manager: {err}")))?;

    manager.set_credential_store(cred_store);
    if oauth.is_some_and(|o| o.allow_missing_issuer) {
        manager.set_allow_missing_issuer(true);
    }
    Ok(manager)
}

/// Restores previously persisted OAuth credentials into `manager` and re-applies any
/// pre-registered confidential `client_secret` so refresh requests authenticate properly.
pub(crate) async fn restore_stored_oauth_credentials(
    manager: &mut AuthorizationManager,
    oauth: Option<&McpOAuthSpec>,
    client_secret: Option<&str>,
) -> Result<bool> {
    let restored = manager.initialize_from_store().await.map_err(|err| {
        McpError::OAuth(format!("failed to load stored OAuth credentials: {err}"))
    })?;
    if restored
        && let (Some(secret), Some(client_id)) =
            (client_secret, oauth.and_then(|o| o.client_id.as_deref()))
    {
        let mut cfg = OAuthClientConfig::new(client_id, "http://127.0.0.1/callback")
            .with_client_secret(secret);
        if let Some(scopes) = oauth.map(|o| &o.scopes).filter(|s| !s.is_empty()) {
            cfg = cfg.with_scopes(scopes.clone());
        }
        manager.configure_client(cfg).map_err(|err| {
            McpError::OAuth(format!(
                "failed to configure confidential OAuth client: {err}"
            ))
        })?;
    }
    Ok(restored)
}

fn build_authorization_request(
    req: &McpAuthBeginRequest,
    oauth: Option<&McpOAuthSpec>,
    client_secret: Option<&str>,
    cached_challenge: Option<&str>,
) -> AuthorizationRequest {
    let mut auth_req = AuthorizationRequest::new(&req.redirect_uri).with_client_name(CLIENT_NAME);

    let effective_scopes: Vec<String> = if !req.scopes.is_empty() {
        req.scopes.clone()
    } else if let Some(scopes) = oauth.map(|o| &o.scopes).filter(|s| !s.is_empty()) {
        scopes.clone()
    } else {
        Vec::new()
    };

    if effective_scopes.is_empty() {
        auth_req = auth_req.with_initial_scope_selection();
    } else {
        auth_req = auth_req.with_scopes(effective_scopes);
    }

    if let Some(challenge) = cached_challenge {
        auth_req = auth_req.with_challenge(challenge);
    }

    if let Some(oauth) = oauth {
        if let Some(client_id) = &oauth.client_id {
            auth_req = auth_req.with_preregistered_client(client_id);
            if let Some(secret) = client_secret {
                auth_req = auth_req.with_client_secret(secret);
            }
        }
        if let Some(meta_url) = &oauth.client_metadata_url {
            auth_req = auth_req.with_client_metadata_url(meta_url);
        }
    }

    auth_req
}

fn validate_redirect_uri(raw: &str) -> Result<()> {
    let parsed = Url::parse(raw)
        .map_err(|err| McpError::InvalidArgument(format!("invalid redirect_uri: {err}")))?;
    let host = parsed.host_str().unwrap_or_default();
    let is_loopback = matches!(host, "127.0.0.1" | "localhost" | "[::1]");
    match parsed.scheme() {
        "https" => Ok(()),
        "http" if is_loopback => Ok(()),
        _ => Err(McpError::InvalidArgument(
            "redirect_uri must use https:// or http://127.0.0.1 / http://localhost".to_owned(),
        )),
    }
}

fn extract_scopes_from_authorize_url(url: &str) -> Vec<String> {
    Url::parse(url)
        .ok()
        .and_then(|u| {
            u.query_pairs()
                .find(|(k, _)| k == "scope")
                .map(|(_, v)| v.split_whitespace().map(str::to_owned).collect())
        })
        .unwrap_or_default()
}

fn mint_auth_id() -> String {
    let mut bytes = [0_u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    let mut id = String::with_capacity(5 + bytes.len() * 2);
    id.push_str("auth_");
    for b in bytes {
        let _ = write!(&mut id, "{b:02x}");
    }
    id
}
