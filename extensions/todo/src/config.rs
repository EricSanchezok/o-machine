// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Hot-reloadable declarative runtime configuration for `oms-ext-todo` aligned 1:1 with
//! `extensions/todo/extension.toml` `[config]`.

use proto::{ExtensionConfigSnapshot, Value};
use serde::{Deserialize, Serialize};

use crate::contract::{
    CONFIG_KEY_ARCHIVE_RETENTION_DAYS, CONFIG_KEY_MAX_INJECT_BYTES, CONFIG_KEY_MAX_ITEMS, Result,
    TodoError,
};

/// Default maximum items permitted in a single Bot's active todo list.
pub const DEFAULT_MAX_ITEMS: usize = 15;
/// Minimum valid `max_items` configuration value.
pub const MIN_MAX_ITEMS: usize = 1;
/// Maximum valid `max_items` configuration value.
pub const MAX_MAX_ITEMS: usize = 50;

/// Default UTF-8 byte ceiling for `<todo_list>` `BeforeInfer` context injection.
pub const DEFAULT_MAX_INJECT_BYTES: usize = 4_096;
/// Minimum valid `max_inject_bytes` configuration value.
pub const MIN_MAX_INJECT_BYTES: usize = 512;
/// Maximum valid `max_inject_bytes` configuration value.
pub const MAX_MAX_INJECT_BYTES: usize = 16_384;

/// Default retention window (days) for archived snapshots in `todo_history`.
pub const DEFAULT_ARCHIVE_RETENTION_DAYS: u32 = 30;
/// Minimum valid `archive_retention_days` configuration value.
pub const MIN_ARCHIVE_RETENTION_DAYS: u32 = 1;
/// Maximum valid `archive_retention_days` configuration value.
pub const MAX_ARCHIVE_RETENTION_DAYS: u32 = 365;

/// Validated hot-reloadable configuration governing `oms-ext-todo`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoRuntimeConfig {
    /// Maximum items allowed per Bot todo list (`1..=50`, default `15`).
    pub max_items: usize,
    /// Maximum UTF-8 bytes injected into `<todo_list>` (`512..=16384`, default `4096`).
    pub max_inject_bytes: usize,
    /// Retention window in days for archived snapshots (`1..=365`, default `30`).
    pub archive_retention_days: u32,
}

impl Default for TodoRuntimeConfig {
    fn default() -> Self {
        Self {
            max_items: DEFAULT_MAX_ITEMS,
            max_inject_bytes: DEFAULT_MAX_INJECT_BYTES,
            archive_retention_days: DEFAULT_ARCHIVE_RETENTION_DAYS,
        }
    }
}

impl TodoRuntimeConfig {
    /// Validates all numeric bounds against the declarative manifest contract.
    pub fn validate(&self) -> Result<()> {
        if !(MIN_MAX_ITEMS..=MAX_MAX_ITEMS).contains(&self.max_items) {
            return Err(TodoError::InvalidArgument(format!(
                "{CONFIG_KEY_MAX_ITEMS} must be in {MIN_MAX_ITEMS}..={MAX_MAX_ITEMS} (got {})",
                self.max_items
            )));
        }
        if !(MIN_MAX_INJECT_BYTES..=MAX_MAX_INJECT_BYTES).contains(&self.max_inject_bytes) {
            return Err(TodoError::InvalidArgument(format!(
                "{CONFIG_KEY_MAX_INJECT_BYTES} must be in {MIN_MAX_INJECT_BYTES}..={MAX_MAX_INJECT_BYTES} (got {})",
                self.max_inject_bytes
            )));
        }
        if !(MIN_ARCHIVE_RETENTION_DAYS..=MAX_ARCHIVE_RETENTION_DAYS)
            .contains(&self.archive_retention_days)
        {
            return Err(TodoError::InvalidArgument(format!(
                "{CONFIG_KEY_ARCHIVE_RETENTION_DAYS} must be in {MIN_ARCHIVE_RETENTION_DAYS}..={MAX_ARCHIVE_RETENTION_DAYS} (got {})",
                self.archive_retention_days
            )));
        }
        Ok(())
    }

    /// Resolves a validated [`TodoRuntimeConfig`] from a host-managed [`ExtensionConfigSnapshot`]
    /// (`revision > 0`), falling back cleanly to `defaults` on standalone runs (`revision == 0`).
    pub fn from_snapshot(snapshot: &ExtensionConfigSnapshot, defaults: &Self) -> Result<Self> {
        if snapshot.revision == 0 && snapshot.values.is_empty() {
            defaults.validate()?;
            return Ok(defaults.clone());
        }
        Self::parse_lookup(|key| snapshot.values.get(key), defaults)
    }

    /// Resolves and validates a config overlay from a raw JSON object map (used by `todo.test_config`).
    pub fn from_values(values: &serde_json::Map<String, Value>, defaults: &Self) -> Result<Self> {
        Self::parse_lookup(|key| values.get(key), defaults)
    }

    fn parse_lookup<'a>(get: impl Fn(&str) -> Option<&'a Value>, defaults: &Self) -> Result<Self> {
        let max_items = match get(CONFIG_KEY_MAX_ITEMS) {
            Some(val) => parse_usize_field(CONFIG_KEY_MAX_ITEMS, val)?,
            None => defaults.max_items,
        };
        let max_inject_bytes = match get(CONFIG_KEY_MAX_INJECT_BYTES) {
            Some(val) => parse_usize_field(CONFIG_KEY_MAX_INJECT_BYTES, val)?,
            None => defaults.max_inject_bytes,
        };
        let archive_retention_days = match get(CONFIG_KEY_ARCHIVE_RETENTION_DAYS) {
            Some(val) => parse_u32_field(CONFIG_KEY_ARCHIVE_RETENTION_DAYS, val)?,
            None => defaults.archive_retention_days,
        };
        let cfg = Self {
            max_items,
            max_inject_bytes,
            archive_retention_days,
        };
        cfg.validate()?;
        Ok(cfg)
    }
}

fn parse_usize_field(key: &str, value: &Value) -> Result<usize> {
    let raw = value
        .as_u64()
        .ok_or_else(|| TodoError::InvalidArgument(format!("{key} must be a positive integer")))?;
    usize::try_from(raw)
        .map_err(|_| TodoError::InvalidArgument(format!("{key} value {raw} out of range")))
}

fn parse_u32_field(key: &str, value: &Value) -> Result<u32> {
    let raw = value
        .as_u64()
        .ok_or_else(|| TodoError::InvalidArgument(format!("{key} must be a positive integer")))?;
    u32::try_from(raw)
        .map_err(|_| TodoError::InvalidArgument(format!("{key} value {raw} out of range")))
}
