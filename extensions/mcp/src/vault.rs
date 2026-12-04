// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Host `0600` MCP secret & OAuth credential vault (`<data-dir>/mcp/{secrets,oauth}/`) with
//! single-flight refresh token rotation locking, `invalid_grant` purge notifications, and
//! injectable zero-`std::env` baseline environment & `${ENV_VAR}` placeholder resolution.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use host::fs::{ensure_secure_dir, verify_secret_file_permissions, write_secret_0600_atomic};
use rmcp::transport::auth::{
    AuthError, CredentialRefreshGuard, CredentialStore, StoredCredentials,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, mpsc};
use zeroize::Zeroize as _;

use crate::contract::{McpError, McpSecretUpdate, Result};

/// Allowlisted safe ambient OS environment variables inherited by hardened `stdio` child processes.
///
/// Explicitly excludes provider API keys (`OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`),
/// cloud credentials (`AWS_*`), and `OMACHINE_*` operational variables.
pub const SAFE_STDIO_BASELINE_ENV_KEYS: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TMPDIR",
    "TERM",
    "TZ",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "no_proxy",
    "SYSTEMROOT",
    "COMSPEC",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
];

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

    /// Expands `"${VAR}"` references in `raw` against the server's `secrets.env > Process Env`
    /// overlay, returning a clear error if any referenced variable is missing.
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

impl fmt::Debug for McpEnvSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let baseline_keys: Vec<&str> = self.baseline.keys().map(String::as_str).collect();
        f.debug_struct("McpEnvSnapshot")
            .field("baseline_keys", &baseline_keys)
            .field("placeholder_var_count", &self.placeholder_vars.len())
            .finish()
    }
}

/// Per-server inline secrets persisted strictly inside `0600 <data-dir>/mcp/secrets/<name>.json`.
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

/// Host filesystem vault (`0700` dirs, `0600` atomic files) isolating MCP inline secrets and OAuth
/// tokens from `StateStore` (`o-machine.db`) and `workspace/`.
pub struct McpSecretVault {
    secrets_dir: PathBuf,
    oauth_dir: PathBuf,
    refresh_locks: RwLock<HashMap<String, Arc<Mutex<()>>>>,
}

impl fmt::Debug for McpSecretVault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpSecretVault")
            .field("secrets_dir", &self.secrets_dir)
            .field("oauth_dir", &self.oauth_dir)
            .finish_non_exhaustive()
    }
}

impl McpSecretVault {
    /// Creates a vault rooted at `mcp_dir` (`<data-dir>/mcp`), ensuring `0700` subdirectories.
    pub fn new(mcp_dir: impl AsRef<Path>) -> Result<Self> {
        let root = mcp_dir.as_ref();
        let secrets_dir = root.join("secrets");
        let oauth_dir = root.join("oauth");
        ensure_secure_dir(root).map_err(|err| McpError::Vault(err.to_string()))?;
        ensure_secure_dir(&secrets_dir).map_err(|err| McpError::Vault(err.to_string()))?;
        ensure_secure_dir(&oauth_dir).map_err(|err| McpError::Vault(err.to_string()))?;
        Ok(Self {
            secrets_dir,
            oauth_dir,
            refresh_locks: RwLock::new(HashMap::new()),
        })
    }

    fn secret_path(&self, server_name: &str) -> PathBuf {
        self.secrets_dir.join(format!("{server_name}.json"))
    }

    fn oauth_path(&self, server_name: &str) -> PathBuf {
        self.oauth_dir.join(format!("{server_name}.json"))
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
    pub fn load_secrets(&self, server_name: &str) -> Result<McpServerSecrets> {
        let path = self.secret_path(server_name);
        if !path.exists() {
            return Ok(McpServerSecrets::default());
        }
        verify_secret_file_permissions(&path).map_err(|err| McpError::Vault(err.to_string()))?;
        let mut raw = fs::read_to_string(&path).map_err(|err| {
            McpError::Vault(format!("failed to read '{}': {err}", path.display()))
        })?;
        let parsed = serde_json::from_str::<McpServerSecrets>(&raw).map_err(|err| {
            McpError::Vault(format!("invalid secret file '{}': {err}", path.display()))
        });
        raw.zeroize();
        parsed
    }

    /// Persists `secrets` atomically with `0600` permissions (removes the file when empty).
    pub fn save_secrets(&self, server_name: &str, secrets: &McpServerSecrets) -> Result<()> {
        let path = self.secret_path(server_name);
        if secrets.is_empty() {
            remove_if_exists(&path)?;
            return Ok(());
        }
        let mut encoded = serde_json::to_vec_pretty(secrets)
            .map_err(|err| McpError::Vault(format!("serialize secrets failed: {err}")))?;
        let write_res = write_secret_0600_atomic(&path, &encoded);
        encoded.zeroize();
        write_res.map_err(|err| McpError::Vault(err.to_string()))
    }

    /// Merges a partial [`McpSecretUpdate`] into the existing `0600` secret file for `server_name`.
    pub fn apply_secret_update(
        &self,
        server_name: &str,
        update: &McpSecretUpdate,
    ) -> Result<McpServerSecrets> {
        let mut current = self.load_secrets(server_name)?;
        if update.is_empty() {
            return Ok(current);
        }
        if let Some(env) = &update.secret_env {
            current.secret_env.clone_from(env);
        }
        if let Some(headers) = &update.secret_headers {
            current.secret_headers.clone_from(headers);
        }
        if let Some(client_secret) = &update.oauth_client_secret {
            current.oauth_client_secret.clone_from(client_secret);
        }
        self.save_secrets(server_name, &current)?;
        Ok(current)
    }

    /// Returns `true` when stored OAuth token credentials exist for `server_name`.
    #[must_use]
    pub fn has_oauth_tokens(&self, server_name: &str) -> bool {
        let path = self.oauth_path(server_name);
        if !path.exists() {
            return false;
        }
        if verify_secret_file_permissions(&path).is_err() {
            return false;
        }
        fs::read_to_string(&path).is_ok_and(|mut raw| {
            let has = serde_json::from_str::<StoredCredentials>(&raw)
                .is_ok_and(|c| c.token_response.is_some());
            raw.zeroize();
            has
        })
    }

    /// Deletes stored OAuth credentials for `server_name`, returning `true` if a file was removed.
    pub fn clear_oauth_tokens(&self, server_name: &str) -> Result<bool> {
        remove_if_exists(&self.oauth_path(server_name))
    }

    /// Removes both `secrets/<name>.json` and `oauth/<name>.json` and drops any cached lock.
    pub fn delete_server_files(&self, server_name: &str) -> Result<()> {
        let _ = remove_if_exists(&self.secret_path(server_name))?;
        let _ = remove_if_exists(&self.oauth_path(server_name))?;
        self.refresh_locks
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(server_name);
        Ok(())
    }

    /// Creates an [`McpFileCredentialStore`] backed by `0600 <mcp_dir>/oauth/<name>.json` with
    /// single-flight refresh coordination and optional `invalid_grant` supervisor notification.
    #[must_use]
    pub fn oauth_credential_store(
        &self,
        server_name: &str,
        on_invalid_grant: Option<mpsc::UnboundedSender<String>>,
    ) -> McpFileCredentialStore {
        McpFileCredentialStore {
            server_name: server_name.to_owned(),
            path: self.oauth_path(server_name),
            refresh_lock: self.refresh_lock_for(server_name),
            on_invalid_grant,
        }
    }
}

/// `0600` file-backed `rmcp::transport::auth::CredentialStore` with per-server single-flight
/// refresh token rotation lock and definitive `invalid_grant` purge callback.
#[derive(Clone)]
pub struct McpFileCredentialStore {
    server_name: String,
    path: PathBuf,
    refresh_lock: Arc<Mutex<()>>,
    on_invalid_grant: Option<mpsc::UnboundedSender<String>>,
}

impl fmt::Debug for McpFileCredentialStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpFileCredentialStore")
            .field("server_name", &self.server_name)
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl CredentialStore for McpFileCredentialStore {
    async fn load(&self) -> std::result::Result<Option<StoredCredentials>, AuthError> {
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || read_stored_credentials(&path))
            .await
            .map_err(|err| {
                AuthError::CredentialStoreError(format!("credential load task failed: {err}"))
            })?
    }

    async fn save(&self, credentials: StoredCredentials) -> std::result::Result<(), AuthError> {
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || write_stored_credentials(&path, &credentials))
            .await
            .map_err(|err| {
                AuthError::CredentialStoreError(format!("credential save task failed: {err}"))
            })?
    }

    async fn clear(&self) -> std::result::Result<(), AuthError> {
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            remove_if_exists(&path)
                .map(|_| ())
                .map_err(|err| AuthError::CredentialStoreError(err.to_string()))
        })
        .await
        .map_err(|err| {
            AuthError::CredentialStoreError(format!("credential clear task failed: {err}"))
        })?
    }

    async fn on_refresh_token_rejected(
        &self,
        rejected: &StoredCredentials,
    ) -> std::result::Result<(), AuthError> {
        let path = self.path.clone();
        let rejected_client_id = rejected.client_id.clone();
        let rejected_refresh = extract_refresh_token(rejected);
        let cleared =
            tokio::task::spawn_blocking(move || -> std::result::Result<bool, AuthError> {
                let Some(current) = read_stored_credentials(&path)? else {
                    return Ok(false);
                };
                let current_refresh = extract_refresh_token(&current);
                if current.client_id == rejected_client_id && current_refresh == rejected_refresh {
                    let _ = remove_if_exists(&path)
                        .map_err(|err| AuthError::CredentialStoreError(err.to_string()))?;
                    Ok(true)
                } else {
                    Ok(false)
                }
            })
            .await
            .map_err(|err| {
                AuthError::CredentialStoreError(format!("invalid_grant cleanup task failed: {err}"))
            })??;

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

fn extract_refresh_token(creds: &StoredCredentials) -> Option<String> {
    let token = creds.token_response.as_ref()?;
    serde_json::to_value(token).ok().and_then(|v| {
        v.get("refresh_token")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    })
}

fn read_stored_credentials(
    path: &Path,
) -> std::result::Result<Option<StoredCredentials>, AuthError> {
    if !path.exists() {
        return Ok(None);
    }
    verify_secret_file_permissions(path)
        .map_err(|err| AuthError::CredentialStoreError(err.to_string()))?;
    let mut raw = fs::read_to_string(path).map_err(|err| {
        AuthError::CredentialStoreError(format!("failed to read '{}': {err}", path.display()))
    })?;
    let parsed = serde_json::from_str::<StoredCredentials>(&raw).map_err(|err| {
        AuthError::CredentialStoreError(format!(
            "invalid OAuth credentials '{}': {err}",
            path.display()
        ))
    });
    raw.zeroize();
    parsed.map(Some)
}

fn write_stored_credentials(
    path: &Path,
    credentials: &StoredCredentials,
) -> std::result::Result<(), AuthError> {
    let mut bytes = serde_json::to_vec_pretty(credentials).map_err(|err| {
        AuthError::CredentialStoreError(format!("serialize OAuth credentials failed: {err}"))
    })?;
    let res = write_secret_0600_atomic(path, &bytes);
    bytes.zeroize();
    res.map_err(|err| AuthError::CredentialStoreError(err.to_string()))
}

fn remove_if_exists(path: &Path) -> Result<bool> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(McpError::Vault(format!(
            "failed to remove '{}': {err}",
            path.display()
        ))),
    }
}
