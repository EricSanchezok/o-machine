// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Host-owned isolated persistence for declarative extension configuration (`[config]`):
//! - Non-secret values and redacted secret timestamps live in `StateStore["host:ext_config:<id>"]`.
//! - Encrypted secret values live in `SecretStore` namespace `"ext"` (`ext.vault`, key `"config:<id>"`),
//!   physically disjoint from extension-accessible `ext:<id>:*` state and `<id>.vault` secrets.
//! - Secret persistence and state persistence roll back atomically on write failure.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use kernel::Clock;
use kernel::store::{SecretStore, StateStore};
use proto::{
    ConfigSuggestionSource, ExtensionConfigPatchRequest, ExtensionConfigSchema,
    ExtensionConfigSnapshot, ExtensionConfigView, ExtensionId, SecretFieldStatus, Value,
};
use serde::{Deserialize, Serialize};
use tracing::warn;
use zeroize::{Zeroize as _, Zeroizing};

use crate::error::{Result, ServerError};

const EXT_CONFIG_STATE_PREFIX: &str = "host:ext_config:";
const EXT_CONFIG_SECRET_NAMESPACE: &str = "ext";
const EXT_CONFIG_SECRET_KEY_PREFIX: &str = "config:";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StoredExtensionConfig {
    #[serde(default)]
    schema_version: u32,
    #[serde(default)]
    revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    updated_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    values: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    secret_updated_at_ms: BTreeMap<String, i64>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct StoredExtensionConfigSecrets {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    secrets: BTreeMap<String, String>,
}

impl fmt::Debug for StoredExtensionConfigSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredExtensionConfigSecrets")
            .field("secret_keys", &self.secrets.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl Drop for StoredExtensionConfigSecrets {
    fn drop(&mut self) {
        for val in self.secrets.values_mut() {
            val.zeroize();
        }
    }
}

impl StoredExtensionConfigSecrets {
    fn is_empty(&self) -> bool {
        self.secrets.is_empty()
    }
}

/// Evaluated configuration readiness snapshot shared between `ExtensionHost` and `ExtensionActor`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ConfigReadiness {
    pub(crate) ready: bool,
    pub(crate) revision: u64,
    pub(crate) missing_required: Vec<String>,
}

/// Host-managed store for declarative extension configuration backed by `StateStore` and `ext.vault`.
#[derive(Clone)]
pub(crate) struct ExtensionConfigStore {
    state: Arc<dyn StateStore>,
    secrets: Option<Arc<dyn SecretStore>>,
    clock: Arc<dyn Clock>,
}

impl ExtensionConfigStore {
    pub(crate) fn new(
        state: Arc<dyn StateStore>,
        secrets: Option<Arc<dyn SecretStore>>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            state,
            secrets,
            clock,
        }
    }

    /// Evaluates whether an installed extension satisfies all visible `required` `[config]` fields.
    pub(crate) async fn evaluate_readiness(
        &self,
        id: &ExtensionId,
        schema: &ExtensionConfigSchema,
    ) -> Result<ConfigReadiness> {
        let stored = self.load_state(id).await?;
        let secrets = self.load_secrets(id).await?;
        let set_secret_keys: BTreeSet<String> = secrets.secrets.keys().cloned().collect();
        let eval = schema.evaluate(&stored.values, &set_secret_keys);
        Ok(ConfigReadiness {
            ready: eval.missing_required.is_empty(),
            revision: stored.revision,
            missing_required: eval.missing_required,
        })
    }

    /// Builds a complete redacted operator view (`"ext.config.get"`), never exposing secret plaintext.
    pub(crate) async fn build_view(
        &self,
        id: &ExtensionId,
        schema: &ExtensionConfigSchema,
        resolved_sources: BTreeMap<ConfigSuggestionSource, Vec<String>>,
    ) -> Result<ExtensionConfigView> {
        let stored = self.load_state(id).await?;
        let secrets = self.load_secrets(id).await?;
        Ok(assemble_view(
            id,
            schema,
            &stored,
            &secrets,
            resolved_sources,
        ))
    }

    /// Builds a decrypted runtime snapshot exclusively for `"ext.config.self"` (omitting hidden fields).
    pub(crate) async fn build_runtime_snapshot(
        &self,
        id: &ExtensionId,
        schema: &ExtensionConfigSchema,
    ) -> Result<ExtensionConfigSnapshot> {
        let stored = self.load_state(id).await?;
        let secrets = self.load_secrets(id).await?;
        let set_secret_keys: BTreeSet<String> = secrets.secrets.keys().cloned().collect();
        let eval = schema.evaluate(&stored.values, &set_secret_keys);

        let mut active_secrets = BTreeMap::new();
        for field in &schema.fields {
            if field.secret
                && eval.visible_fields.contains(&field.key)
                && let Some(val) = secrets.secrets.get(&field.key)
            {
                active_secrets.insert(field.key.clone(), val.clone());
            }
        }

        Ok(ExtensionConfigSnapshot {
            extension_id: id.to_string(),
            schema_version: schema.schema_version,
            revision: stored.revision,
            values: eval.effective_values,
            secrets: active_secrets,
        })
    }

    /// Atomically validates and persists a Delta Patch (`set` / `unset`), returning the updated
    /// redacted view, readiness state, and whether any durable mutation occurred.
    pub(crate) async fn apply_patch(
        &self,
        id: &ExtensionId,
        schema: &ExtensionConfigSchema,
        req: &ExtensionConfigPatchRequest,
        resolved_sources: BTreeMap<ConfigSuggestionSource, Vec<String>>,
    ) -> Result<(ExtensionConfigView, ConfigReadiness, bool)> {
        let mut stored = self.load_state(id).await?;
        let prev_secrets = self.load_secrets(id).await?;

        let existing_non_secret_keys: BTreeSet<String> = stored.values.keys().cloned().collect();
        let existing_secret_keys: BTreeSet<String> = prev_secrets.secrets.keys().cloned().collect();
        let patch = schema
            .validate_patch(req, &existing_non_secret_keys, &existing_secret_keys)
            .map_err(ServerError::InvalidArgument)?;

        if patch.is_empty() {
            let view = assemble_view(id, schema, &stored, &prev_secrets, resolved_sources);
            let readiness = ConfigReadiness {
                ready: view.missing_required.is_empty(),
                revision: stored.revision,
                missing_required: view.missing_required.clone(),
            };
            return Ok((view, readiness, false));
        }

        let now_ms = self.clock.now_ms();
        let mut next_secrets = prev_secrets.clone();
        let mut secrets_mutated = false;
        let mut state_mutated = false;

        for (key, val) in &patch.non_secret_set {
            if stored.values.get(key) != Some(val) {
                stored.values.insert(key.clone(), val.clone());
                state_mutated = true;
            }
        }
        for key in &patch.non_secret_unset {
            if stored.values.remove(key).is_some() {
                state_mutated = true;
            }
        }
        for (key, raw_secret) in &patch.secret_set {
            next_secrets.secrets.insert(key.clone(), raw_secret.clone());
            stored.secret_updated_at_ms.insert(key.clone(), now_ms);
            secrets_mutated = true;
            state_mutated = true;
        }
        for key in &patch.secret_unset {
            let removed_secret = next_secrets.secrets.remove(key).is_some();
            let removed_ts = stored.secret_updated_at_ms.remove(key).is_some();
            if removed_secret {
                secrets_mutated = true;
            }
            if removed_secret || removed_ts {
                state_mutated = true;
            }
        }

        if !state_mutated && !secrets_mutated {
            let view = assemble_view(id, schema, &stored, &prev_secrets, resolved_sources);
            let readiness = ConfigReadiness {
                ready: view.missing_required.is_empty(),
                revision: stored.revision,
                missing_required: view.missing_required.clone(),
            };
            return Ok((view, readiness, false));
        }

        if secrets_mutated {
            self.write_secrets(id, &next_secrets).await?;
        }

        stored.schema_version = schema.schema_version;
        stored.revision = stored.revision.saturating_add(1);
        stored.updated_at_ms = Some(now_ms);
        let state_key = state_key_for(id);
        let state_json = serde_json::to_value(&stored).map_err(|err| {
            ServerError::Config(format!(
                "serialize host extension config for '{id}' failed: {err}"
            ))
        })?;
        if let Err(err) = self.state.set(&state_key, state_json).await {
            if secrets_mutated && let Err(rb_err) = self.write_secrets(id, &prev_secrets).await {
                warn!(
                    extension_id = %id,
                    error = %rb_err,
                    "failed to roll back ext.vault secrets after state write error"
                );
            }
            return Err(err.into());
        }

        let view = assemble_view(id, schema, &stored, &next_secrets, resolved_sources);
        let readiness = ConfigReadiness {
            ready: view.missing_required.is_empty(),
            revision: stored.revision,
            missing_required: view.missing_required.clone(),
        };
        Ok((view, readiness, true))
    }

    /// Permanently wipes both `host:ext_config:<id>` and `ext.vault["config:<id>"]` on `ext.remove`.
    ///
    /// Returns `(wiped_state_keys, wiped_secret_entries)`.
    pub(crate) async fn wipe(&self, id: &ExtensionId) -> Result<(usize, usize)> {
        let state_key = state_key_for(id);
        let had_state = self.state.get(&state_key).await?.is_some();
        if had_state {
            self.state.delete(&state_key).await?;
        }
        let wiped_secrets = if let Some(store) = &self.secrets {
            let secret_key = secret_key_for(id);
            let count = match store.get(EXT_CONFIG_SECRET_NAMESPACE, &secret_key).await? {
                Some(raw) => serde_json::from_str::<StoredExtensionConfigSecrets>(&raw)
                    .map_or(1, |parsed| parsed.secrets.len().max(1)),
                None => 0,
            };
            if count > 0 {
                let _ = store
                    .delete(EXT_CONFIG_SECRET_NAMESPACE, &secret_key)
                    .await?;
            }
            count
        } else {
            0
        };
        Ok((usize::from(had_state), wiped_secrets))
    }

    async fn load_state(&self, id: &ExtensionId) -> Result<StoredExtensionConfig> {
        let key = state_key_for(id);
        let Some(raw) = self.state.get(&key).await? else {
            return Ok(StoredExtensionConfig::default());
        };
        serde_json::from_value(raw).map_err(|err| {
            ServerError::Config(format!("corrupted host extension config at '{key}': {err}"))
        })
    }

    async fn load_secrets(&self, id: &ExtensionId) -> Result<StoredExtensionConfigSecrets> {
        let Some(store) = &self.secrets else {
            return Ok(StoredExtensionConfigSecrets::default());
        };
        let key = secret_key_for(id);
        let Some(raw) = store.get(EXT_CONFIG_SECRET_NAMESPACE, &key).await? else {
            return Ok(StoredExtensionConfigSecrets::default());
        };
        let raw = Zeroizing::new(raw);
        serde_json::from_str(&raw).map_err(|err| {
            ServerError::Config(format!(
                "corrupted host extension config secrets for '{id}': {err}"
            ))
        })
    }

    async fn write_secrets(
        &self,
        id: &ExtensionId,
        secrets: &StoredExtensionConfigSecrets,
    ) -> Result<()> {
        let store = self.secrets.as_deref().ok_or_else(|| {
            ServerError::InvalidArgument(
                "host secret store is not configured; cannot persist secret config fields"
                    .to_owned(),
            )
        })?;
        let key = secret_key_for(id);
        if secrets.is_empty() {
            let _ = store.delete(EXT_CONFIG_SECRET_NAMESPACE, &key).await?;
            return Ok(());
        }
        let encoded = serde_json::to_string(secrets).map_err(|err| {
            ServerError::Config(format!(
                "serialize host extension config secrets for '{id}' failed: {err}"
            ))
        })?;
        store
            .set(EXT_CONFIG_SECRET_NAMESPACE, &key, encoded)
            .await?;
        Ok(())
    }
}

fn assemble_view(
    id: &ExtensionId,
    schema: &ExtensionConfigSchema,
    stored: &StoredExtensionConfig,
    secrets: &StoredExtensionConfigSecrets,
    resolved_sources: BTreeMap<ConfigSuggestionSource, Vec<String>>,
) -> ExtensionConfigView {
    let set_secret_keys: BTreeSet<String> = secrets.secrets.keys().cloned().collect();
    let eval = schema.evaluate(&stored.values, &set_secret_keys);

    let mut known_values = BTreeMap::new();
    let mut secret_statuses = BTreeMap::new();
    for field in &schema.fields {
        if field.secret {
            let is_set = secrets.secrets.contains_key(&field.key);
            secret_statuses.insert(
                field.key.clone(),
                SecretFieldStatus {
                    is_set,
                    updated_at_ms: is_set
                        .then(|| stored.secret_updated_at_ms.get(&field.key).copied())
                        .flatten(),
                },
            );
        } else if let Some(val) = stored.values.get(&field.key) {
            known_values.insert(field.key.clone(), val.clone());
        }
    }

    ExtensionConfigView {
        extension_id: id.clone(),
        schema_version: schema.schema_version,
        revision: stored.revision,
        updated_at_ms: stored.updated_at_ms,
        schema: schema.clone(),
        values: known_values,
        effective_values: eval.effective_values,
        secrets: secret_statuses,
        missing_required: eval.missing_required,
        unknown_stored_keys: eval.unknown_stored_keys,
        resolved_sources,
    }
}

fn state_key_for(id: &ExtensionId) -> String {
    format!("{EXT_CONFIG_STATE_PREFIX}{id}")
}

fn secret_key_for(id: &ExtensionId) -> String {
    format!("{EXT_CONFIG_SECRET_KEY_PREFIX}{id}")
}
