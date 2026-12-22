// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Host `SecretStore`-backed MCP secret & OAuth credential vault (stored inside `oms`'s
//! encrypted `0600 <data-dir>/secrets/mcp.vault` via `secret.*` Syscalls) with single-flight refresh token
//! rotation locking, `invalid_grant` purge notifications, and injectable zero-`std::env` baseline
//! environment & `${ENV_VAR}` placeholder resolution.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
pub use host::extension::SAFE_CHILD_BASELINE_ENV_KEYS as SAFE_STDIO_BASELINE_ENV_KEYS;
use rmcp::transport::auth::{
    AuthError, CredentialRefreshGuard, CredentialStore, StoredCredentials,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, mpsc};
use zeroize::Zeroize as _;

use crate::contract::{McpError, McpSecretUpdate, Result};
use crate::host_port::SecretVaultStore;

/// Injectable, pure host environment snapshot used by `extensions/mcp` (zero direct `std::env` reads).
#[derive(Default, Clone)]
pub struct McpEnvSnapshot {
    baseline: BTreeMap<String, String>,
    placeholder_vars: BTreeMap<String, String>,
}

impl McpEnvSnapshot {
    /// Builds an [`McpEnvSnapshot`] from explicit baseline and `${ENV_VAR}` lookup maps.
    #[must_use]
    pub fn new(
        baseline: BTreeMap<String, String>,
        placeholder_vars: BTreeMap<String, String>,
    ) -> Self {
        Self {
            baseline,
            placeholder_vars,
        }
    }

    /// Returns the minimal safe OS baseline environment variables for `stdio` child processes.
    #[inline]
    #[must_use]
    pub const fn baseline(&self) -> &BTreeMap<String, String> {
        &self.baseline
    }

    /// Expands `"${VAR}"` references in `raw` against the extension's sandboxed env snapshot,
    /// returning a clear error if any referenced variable is missing.
    pub fn expand_placeholders(&self, raw: &str, context_label: &str) -> Result<String> {
        if !raw.contains("${") {
            return Ok(raw.to_owned());
        }
        let mut out = String::with_capacity(raw.len());
        let mut rest = raw;
        while let Some(start) = rest.find("${") {
            out.push_str(&rest[..start]);
            let after_open = &rest[start + 2..];
            let Some(end) = after_open.find('}') else {
                return Err(McpError::InvalidArgument(format!(
                    "{context_label}: unclosed '${{' placeholder"
                )));
            };
            let var_name = after_open[..end].trim();
            if var_name.is_empty() {
                return Err(McpError::InvalidArgument(format!(
                    "{context_label}: empty '${{}}' placeholder"
                )));
            }
            let val = self
                .placeholder_vars
                .get(var_name)
                .or_else(|| self.baseline.get(var_name))
                .ok_or_else(|| {
                    McpError::InvalidArgument(format!(
                        "{context_label}: referenced environment variable '${{{var_name}}}' is not set"
                    ))
                })?;
            out.push_str(val);
            rest = &after_open[end + 1..];
        }
        out.push_str(rest);
        Ok(out)
    }
}

impl Drop for McpEnvSnapshot {
    fn drop(&mut self) {
        for val in self.baseline.values_mut() {
            val.zeroize();
        }
        for val in self.placeholder_vars.values_mut() {
            val.zeroize();
        }
    }
}

impl fmt::Debug for McpEnvSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let baseline_keys: Vec<&str> = self.baseline.keys().map(String::as_str).collect();
        f.debug_struct("McpEnvSnapshot")
            .field("baseline_keys", &baseline_keys)
            .field("placeholder_var_count", &self.placeholder_vars.len())
            .finish()
    }
}

/// Per-server inline secrets persisted strictly inside host `SecretStore` (`"server:<name>"`).
#[derive(Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerSecrets {
    /// Secret `stdio` child-process environment variables.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub secret_env: BTreeMap<String, String>,
    /// Secret HTTP headers (e.g. `Authorization`, `X-API-Key`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub secret_headers: BTreeMap<String, String>,
    /// Optional OAuth 2.1 pre-registered confidential `client_secret`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_client_secret: Option<String>,
}

impl McpServerSecrets {
    /// Returns `true` when no inline secrets are stored.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.secret_env.is_empty()
            && self.secret_headers.is_empty()
            && self.oauth_client_secret.is_none()
    }

    /// Returns sorted secret environment variable names (never values).
    #[must_use]
    pub fn secret_env_keys(&self) -> Vec<String> {
        self.secret_env.keys().cloned().collect()
    }

    /// Returns sorted secret HTTP header names (never values).
    #[must_use]
    pub fn secret_header_keys(&self) -> Vec<String> {
        self.secret_headers.keys().cloned().collect()
    }
}

impl Drop for McpServerSecrets {
    fn drop(&mut self) {
        for val in self.secret_env.values_mut() {
            val.zeroize();
        }
        for val in self.secret_headers.values_mut() {
            val.zeroize();
        }
        if let Some(secret) = self.oauth_client_secret.as_mut() {
            secret.zeroize();
        }
    }
}

impl fmt::Debug for McpServerSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpServerSecrets")
            .field("secret_env_keys", &self.secret_env_keys())
            .field("secret_header_keys", &self.secret_header_keys())
            .field(
                "has_oauth_client_secret",
                &self.oauth_client_secret.is_some(),
            )
            .finish_non_exhaustive()
    }
}

/// Host `SecretStore`-backed vault isolating MCP inline secrets (`"server:<name>"`) and OAuth
/// tokens (`"oauth:<name>"`) inside `oms`'s encrypted `0600 <data-dir>/secrets/mcp.vault`.
pub struct McpSecretVault {
    host: Arc<dyn SecretVaultStore>,
    refresh_locks: RwLock<HashMap<String, Arc<Mutex<()>>>>,
}

impl fmt::Debug for McpSecretVault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpSecretVault").finish_non_exhaustive()
    }
}

impl McpSecretVault {
    /// Creates a vault delegating all secret storage to `host`'s `secret.*` Syscall boundary.
    #[must_use]
    pub fn new(host: Arc<dyn SecretVaultStore>) -> Self {
        Self {
            host,
            refresh_locks: RwLock::new(HashMap::new()),
        }
    }

    fn server_key(server_name: &str) -> String {
        format!("server:{server_name}")
    }

    fn oauth_key(server_name: &str) -> String {
        format!("oauth:{server_name}")
    }

    fn refresh_lock_for(&self, server_name: &str) -> Arc<Mutex<()>> {
        if let Some(lock) = self
            .refresh_locks
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(server_name)
        {
            return Arc::clone(lock);
        }
        let mut map = self
            .refresh_locks
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(
            map.entry(server_name.to_owned())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    /// Loads per-server inline secrets (`McpServerSecrets::default()` when absent).
    pub async fn load_secrets(&self, server_name: &str) -> Result<McpServerSecrets> {
        let key = Self::server_key(server_name);
        let Some(mut raw) = self.host.secret_get(&key).await? else {
            return Ok(McpServerSecrets::default());
        };
        let parsed = serde_json::from_str::<McpServerSecrets>(&raw)
            .map_err(|err| McpError::Vault(format!("invalid secret payload at '{key}': {err}")));
        raw.zeroize();
        parsed
    }

    /// Persists `secrets` in host `SecretStore` (deletes the entry when empty).
    pub async fn save_secrets(&self, server_name: &str, secrets: &McpServerSecrets) -> Result<()> {
        let key = Self::server_key(server_name);
        if secrets.is_empty() {
            let _ = self.host.secret_delete(&key).await?;
            return Ok(());
        }
        let encoded = serde_json::to_string(secrets)
            .map_err(|err| McpError::Vault(format!("serialize secrets failed: {err}")))?;
        self.host.secret_set(&key, encoded).await
    }

    /// Applies a partial [`McpSecretUpdate`] into the host `SecretStore` for `server_name`:
    /// removes keys listed in `unset_secret_env` / `unset_secret_headers`, upserts keys present in
    /// `secret_env` / `secret_headers` while preserving untouched sibling keys, and updates
    /// `oauth_client_secret` when specified.
    pub async fn apply_secret_update(
        &self,
        server_name: &str,
        update: &McpSecretUpdate,
    ) -> Result<McpServerSecrets> {
        let mut current = self.load_secrets(server_name).await?;
        if update.is_empty() {
            return Ok(current);
        }
        for key in &update.unset_secret_env {
            if let Some(mut removed) = current.secret_env.remove(key) {
                removed.zeroize();
            }
        }
        for name in &update.unset_secret_headers {
            if let Some(mut removed) = current.secret_headers.remove(name) {
                removed.zeroize();
            }
        }
        if let Some(env) = &update.secret_env {
            for (k, v) in env {
                current.secret_env.insert(k.clone(), v.clone());
            }
        }
        if let Some(headers) = &update.secret_headers {
            for (k, v) in headers {
                current.secret_headers.insert(k.clone(), v.clone());
            }
        }
        if let Some(client_secret) = &update.oauth_client_secret {
            if let Some(prev) = current.oauth_client_secret.as_mut() {
                prev.zeroize();
            }
            current.oauth_client_secret.clone_from(client_secret);
        }
        self.save_secrets(server_name, &current).await?;
        Ok(current)
    }

    /// Returns `true` when stored OAuth token credentials exist for `server_name`.
    pub async fn has_oauth_tokens(&self, server_name: &str) -> bool {
        let key = Self::oauth_key(server_name);
        let Ok(Some(mut raw)) = self.host.secret_get(&key).await else {
            return false;
        };
        let has = serde_json::from_str::<StoredCredentials>(&raw)
            .is_ok_and(|c| c.token_response.is_some());
        raw.zeroize();
        has
    }

    /// Deletes stored OAuth credentials for `server_name`, returning `true` if a key was removed.
    pub async fn clear_oauth_tokens(&self, server_name: &str) -> Result<bool> {
        self.host.secret_delete(&Self::oauth_key(server_name)).await
    }

    /// Removes both `"server:<name>"` and `"oauth:<name>"` secrets and drops any cached lock.
    pub async fn delete_server_secrets(&self, server_name: &str) -> Result<()> {
        let _ = self
            .host
            .secret_delete(&Self::server_key(server_name))
            .await?;
        let _ = self
            .host
            .secret_delete(&Self::oauth_key(server_name))
            .await?;
        self.refresh_locks
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(server_name);
        Ok(())
    }

    /// Creates an [`McpHostCredentialStore`] backed by the host `SecretStore` with single-flight
    /// refresh coordination and optional `invalid_grant` supervisor notification.
    #[must_use]
    pub fn oauth_credential_store(
        &self,
        server_name: &str,
        on_invalid_grant: Option<mpsc::UnboundedSender<String>>,
    ) -> McpHostCredentialStore {
        McpHostCredentialStore {
            server_name: server_name.to_owned(),
            secret_key: Self::oauth_key(server_name),
            host: Arc::clone(&self.host),
            refresh_lock: self.refresh_lock_for(server_name),
            on_invalid_grant,
        }
    }
}

/// Host `SecretStore`-backed `rmcp::transport::auth::CredentialStore` with per-server
/// single-flight refresh token rotation lock and definitive `invalid_grant` purge callback.
#[derive(Clone)]
pub struct McpHostCredentialStore {
    server_name: String,
    secret_key: String,
    host: Arc<dyn SecretVaultStore>,
    refresh_lock: Arc<Mutex<()>>,
    on_invalid_grant: Option<mpsc::UnboundedSender<String>>,
}

impl fmt::Debug for McpHostCredentialStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpHostCredentialStore")
            .field("server_name", &self.server_name)
            .field("secret_key", &self.secret_key)
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl CredentialStore for McpHostCredentialStore {
    async fn load(&self) -> std::result::Result<Option<StoredCredentials>, AuthError> {
        let Some(mut raw) = self
            .host
            .secret_get(&self.secret_key)
            .await
            .map_err(|err| AuthError::CredentialStoreError(err.to_string()))?
        else {
            return Ok(None);
        };
        let parsed = serde_json::from_str::<StoredCredentials>(&raw).map_err(|err| {
            AuthError::CredentialStoreError(format!(
                "invalid OAuth credentials at '{}': {err}",
                self.secret_key
            ))
        });
        raw.zeroize();
        parsed.map(Some)
    }

    async fn save(&self, credentials: StoredCredentials) -> std::result::Result<(), AuthError> {
        let encoded = serde_json::to_string(&credentials).map_err(|err| {
            AuthError::CredentialStoreError(format!("serialize OAuth credentials failed: {err}"))
        })?;
        self.host
            .secret_set(&self.secret_key, encoded)
            .await
            .map_err(|err| AuthError::CredentialStoreError(err.to_string()))
    }

    async fn clear(&self) -> std::result::Result<(), AuthError> {
        let _ = self
            .host
            .secret_delete(&self.secret_key)
            .await
            .map_err(|err| AuthError::CredentialStoreError(err.to_string()))?;
        Ok(())
    }

    async fn on_refresh_token_rejected(
        &self,
        rejected: &StoredCredentials,
    ) -> std::result::Result<(), AuthError> {
        let Some(current) = self.load().await? else {
            return Ok(());
        };
        let rejected_refresh = extract_refresh_token(rejected);
        let current_refresh = extract_refresh_token(&current);
        let cleared =
            if current.client_id == rejected.client_id && current_refresh == rejected_refresh {
                self.host
                    .secret_delete(&self.secret_key)
                    .await
                    .map_err(|err| AuthError::CredentialStoreError(err.to_string()))?
            } else {
                false
            };

        if cleared && let Some(tx) = &self.on_invalid_grant {
            let _ = tx.send(self.server_name.clone());
        }
        Ok(())
    }

    async fn acquire_refresh_guard(
        &self,
    ) -> std::result::Result<Option<CredentialRefreshGuard>, AuthError> {
        let guard = Arc::clone(&self.refresh_lock).lock_owned().await;
        Ok(Some(CredentialRefreshGuard::new(guard)))
    }
}

#[derive(Deserialize)]
struct RefreshTokenOnly {
    #[serde(default)]
    refresh_token: Option<String>,
}

fn extract_refresh_token(creds: &StoredCredentials) -> Option<zeroize::Zeroizing<String>> {
    let token = creds.token_response.as_ref()?;
    let encoded = zeroize::Zeroizing::new(serde_json::to_string(token).ok()?);
    let mut parsed: RefreshTokenOnly = serde_json::from_str(&encoded).ok()?;
    parsed.refresh_token.take().map(zeroize::Zeroizing::new)
}
