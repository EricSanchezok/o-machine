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
    AuthorizationManager, AuthorizationRequest, AuthorizationSession, CredentialStore as _,
    OAuthClientConfig, WWWAuthenticateParams,
};
use tokio::sync::{Mutex, mpsc};
use tracing::warn;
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

/// Cached `WWW-Authenticate` challenge along with whether it was observed on a runtime
/// `tools/call` response (where some servers advertise a narrower per-tool PRM URL) and whether
/// it originated from an HTTP 403 `InsufficientScope` response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CachedAuthChallenge {
    pub(crate) header: String,
    pub(crate) from_tool_call: bool,
    pub(crate) insufficient_scope: bool,
}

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
    #[allow(clippy::too_many_lines)]
    pub(crate) async fn begin_authorization(
        &self,
        spec: &McpServerSpec,
        req: &McpAuthBeginRequest,
        cached_challenge: Option<&CachedAuthChallenge>,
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
        let cred_store_reader = cred_store.clone();

        let mut manager = build_auth_manager(
            url,
            oauth.as_ref(),
            *allow_private_oauth_addresses,
            cred_store,
        )
        .await?;

        let parsed_challenge = cached_challenge.and_then(|ch| {
            Url::parse(url)
                .ok()
                .map(|base| WWWAuthenticateParams::parse(&ch.header, &base))
        });
        let has_explicit_scope = parsed_challenge
            .as_ref()
            .and_then(|p| p.scope.as_deref())
            .is_some_and(|s| !s.trim().is_empty());
        let is_insufficient_scope = cached_challenge.is_some_and(|ch| ch.insufficient_scope)
            || parsed_challenge
                .as_ref()
                .is_some_and(WWWAuthenticateParams::is_insufficient_scope);

        let (resolution, challenge_for_request) = if let Some(ch) = cached_challenge {
            if ch.from_tool_call && !has_explicit_scope && !is_insufficient_scope {
                match manager.resolve_metadata().await {
                    Ok(res) if res.source.is_discovered() => (res, None),
                    _ => {
                        let res = manager
                            .resolve_metadata_from_challenge(Some(&ch.header))
                            .await
                            .map_err(|err| {
                                McpError::OAuth(format!("OAuth metadata discovery failed: {err}"))
                            })?;
                        (res, Some(ch.header.as_str()))
                    }
                }
            } else {
                let res = manager
                    .resolve_metadata_from_challenge(Some(&ch.header))
                    .await
                    .map_err(|err| {
                        McpError::OAuth(format!("OAuth metadata discovery failed: {err}"))
                    })?;
                (res, Some(ch.header.as_str()))
            }
        } else {
            let res = manager.resolve_metadata().await.map_err(|err| {
                McpError::OAuth(format!("OAuth metadata discovery failed: {err}"))
            })?;
            (res, None)
        };
        manager.set_metadata(resolution.metadata);

        let step_up_scopes = if is_insufficient_scope
            && req.scopes.is_empty()
            && oauth.as_ref().is_none_or(|o| o.scopes.is_empty())
        {
            let existing = cred_store_reader
                .load()
                .await
                .ok()
                .flatten()
                .filter(|stored| {
                    oauth
                        .as_ref()
                        .and_then(|o| o.client_id.as_deref())
                        .is_none_or(|cid| stored.client_id == cid)
                })
                .map(|stored| stored.granted_scopes)
                .unwrap_or_default();
            let challenged = manager.select_initial_scopes(&[]).await;
            merge_unique_scopes(&existing, &challenged)
        } else {
            Vec::new()
        };

        let auth_req = build_authorization_request(
            req,
            oauth.as_ref(),
            secrets.oauth_client_secret.as_deref(),
            challenge_for_request,
            &step_up_scopes,
        );
        let session = AuthorizationSession::new(manager, auth_req)
            .await
            .map_err(|(_, err)| {
                McpError::OAuth(format!(
                    "failed to start OAuth authorization session: {err}"
                ))
            })?;

        let authorize_url = augment_provider_authorize_url(session.get_authorization_url());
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

/// Restores previously persisted OAuth credentials into `manager`, clears stale tokens when the
/// configured pre-registered `client_id` rotated (for both public PKCE and confidential clients),
/// resolves non-well-known PRM metadata via `cached_challenge` when needed, and re-applies any
/// confidential `client_secret` so refresh requests authenticate properly.
pub(crate) async fn restore_stored_oauth_credentials(
    manager: &mut AuthorizationManager,
    cred_store: &McpHostCredentialStore,
    oauth: Option<&McpOAuthSpec>,
    client_secret: Option<&str>,
    cached_challenge: Option<&str>,
) -> Result<bool> {
    let Some(stored) = cred_store.load().await.map_err(|err| {
        McpError::OAuth(format!("failed to load stored OAuth credentials: {err}"))
    })?
    else {
        return Ok(false);
    };
    if stored.token_response.is_none() {
        return Ok(false);
    }

    if let Some(configured_client_id) = oauth.and_then(|o| o.client_id.as_deref())
        && stored.client_id != configured_client_id
    {
        warn!(
            stored_client_id = %stored.client_id,
            configured_client_id = %configured_client_id,
            "configured OAuth client_id changed; clearing stale stored OAuth credentials"
        );
        cred_store.clear().await.map_err(|err| {
            McpError::OAuth(format!(
                "failed to clear stale OAuth credentials after client_id rotation: {err}"
            ))
        })?;
        return Ok(false);
    }

    if let Some(challenge) = cached_challenge {
        match manager.resolve_metadata().await {
            Ok(res) if res.source.is_discovered() => {
                manager.set_metadata(res.metadata);
            }
            _ => {
                if let Ok(res) = manager
                    .resolve_metadata_from_challenge(Some(challenge))
                    .await
                {
                    manager.set_metadata(res.metadata);
                }
            }
        }
    }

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
    step_up_scopes: &[String],
) -> AuthorizationRequest {
    let mut auth_req = AuthorizationRequest::new(&req.redirect_uri).with_client_name(CLIENT_NAME);

    let effective_scopes: Vec<String> = if !req.scopes.is_empty() {
        req.scopes.clone()
    } else if let Some(scopes) = oauth.map(|o| &o.scopes).filter(|s| !s.is_empty()) {
        scopes.clone()
    } else if !step_up_scopes.is_empty() {
        step_up_scopes.to_vec()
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

/// Appends provider-specific query parameters needed for offline refresh tokens when not already
/// present (Google's `accounts.google.com` does not advertise `offline_access` and requires
/// `access_type=offline` + `prompt=consent`).
pub(crate) fn augment_provider_authorize_url(raw_url: &str) -> String {
    let Ok(mut parsed) = Url::parse(raw_url) else {
        return raw_url.to_owned();
    };
    let is_google = parsed
        .host_str()
        .is_some_and(|h| h.eq_ignore_ascii_case("accounts.google.com"));
    if !is_google {
        return raw_url.to_owned();
    }
    let has_access_type = parsed.query_pairs().any(|(k, _)| k == "access_type");
    let has_prompt = parsed.query_pairs().any(|(k, _)| k == "prompt");
    if has_access_type && has_prompt {
        return raw_url.to_owned();
    }
    {
        let mut pairs = parsed.query_pairs_mut();
        if !has_access_type {
            pairs.append_pair("access_type", "offline");
        }
        if !has_prompt {
            pairs.append_pair("prompt", "consent");
        }
    }
    parsed.into()
}

fn merge_unique_scopes(existing: &[String], additional: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(existing.len() + additional.len());
    for scope in existing.iter().chain(additional.iter()) {
        let trimmed = scope.trim();
        if !trimmed.is_empty() && !out.iter().any(|s| s == trimmed) {
            out.push(trimmed.to_owned());
        }
    }
    out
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
