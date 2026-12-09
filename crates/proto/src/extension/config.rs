// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure serializable declarative extension configuration contracts (`[config]` / `[[config.fields]]`
//! in `extension.toml`), redacted operator views, write-only Delta Patch requests, zeroized runtime
//! snapshots, and the single-source validation & 1-level `visible_when` evaluation engine shared
//! across `oms`, `om`, and `sdk`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Number;
use zeroize::Zeroize as _;

use crate::Value;
use crate::id::ExtensionId;
use crate::permissions::{
    UpcallKind, is_valid_control_action, is_valid_self_namespace_template,
    resolve_self_namespace_template,
};

use super::ExtensionSummary;

/// Default extension-authored configuration schema version (`1`).
pub const DEFAULT_EXTENSION_CONFIG_SCHEMA_VERSION: u32 = 1;

/// Maximum number of declarative configuration fields per extension (`64`).
pub const MAX_EXT_CONFIG_FIELDS: usize = 64;

/// Maximum ASCII length of a configuration field key (`1..=64` `[a-z0-9_]`).
pub const MAX_EXT_CONFIG_KEY_LEN: usize = 64;

/// Maximum number of static `options` allowed on an `enum` config field (`64`).
pub const MAX_EXT_CONFIG_OPTIONS: usize = 64;

/// Maximum number of advisory `suggestions` allowed on a `string` config field (`64`).
pub const MAX_EXT_CONFIG_SUGGESTIONS: usize = 64;

/// Maximum number of items in a `visible_when.in` match list (`32`).
pub const MAX_EXT_CONFIG_COND_IN: usize = 32;

/// Maximum UTF-8 byte length of a non-secret `string` config value (`16 KiB`).
pub const MAX_EXT_CONFIG_STRING_BYTES: usize = 16 * 1024;

/// Maximum UTF-8 byte length of a `secret = true` config value (`64 KiB`).
pub const MAX_EXT_CONFIG_SECRET_BYTES: usize = 64 * 1024;

/// Maximum number of items allowed in a `string_list` config value (`128`).
pub const MAX_EXT_CONFIG_LIST_ITEMS: usize = 128;

/// Maximum UTF-8 byte length of a single item in a `string_list` config value (`4 KiB`).
pub const MAX_EXT_CONFIG_LIST_ITEM_BYTES: usize = 4 * 1024;

/// Maximum UTF-8 byte length of `title` or `description` metadata on a field (`512` bytes).
pub const MAX_EXT_CONFIG_META_BYTES: usize = 512;

/// Returns `true` when `key` is a canonical `snake_case` configuration field identifier
/// (`1..=64` ASCII `[a-z0-9_]`, starting with `[a-z]`, ending with `[a-z0-9]`, no `"__"`).
#[inline]
#[must_use]
pub fn is_valid_config_field_key(key: &str) -> bool {
    let bytes = key.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_EXT_CONFIG_KEY_LEN {
        return false;
    }
    if !bytes[0].is_ascii_lowercase() {
        return false;
    }
    let last = bytes[bytes.len() - 1];
    if !(last.is_ascii_lowercase() || last.is_ascii_digit()) {
        return false;
    }
    if key.contains("__") {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
}

/// Strategy used by `ExtensionHost` when an active running extension's managed config changes.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigReloadMode {
    /// Push `ExtensionServerFrame::ConfigChanged { revision }` to the running process (default).
    #[default]
    Hot,
    /// Gracefully restart the supervised extension process with a fresh bearer token.
    Restart,
}

impl ConfigReloadMode {
    /// Canonical lowercase label matching serde and `extension.toml`.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hot => "hot",
            Self::Restart => "restart",
        }
    }
}

/// Supported scalar and flat-list value types for declarative extension configuration fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigFieldType {
    /// UTF-8 string (supports `secret = true`, `min_len`/`max_len`, `suggestions`, `suggestion_source`).
    String,
    /// Signed 64-bit integer (`min`/`max` optional).
    Integer,
    /// Finite IEEE-754 number (`min`/`max` optional).
    Number,
    /// Boolean flag (`true` / `false`).
    Boolean,
    /// Closed set of non-empty string `options` (never `secret`).
    Enum,
    /// Ordered list of UTF-8 strings (`max_items` bounded, never `secret`).
    StringList,
}

impl ConfigFieldType {
    /// Canonical lowercase label matching serde, TOML, and CLI tables.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Integer => "integer",
            Self::Number => "number",
            Self::Boolean => "boolean",
            Self::Enum => "enum",
            Self::StringList => "string_list",
        }
    }

    const fn can_control_visibility(self) -> bool {
        matches!(self, Self::Enum | Self::String | Self::Boolean)
    }
}

/// Built-in host data source populating live advisory dropdown suggestions in `ext.config.get`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigSuggestionSource {
    /// Live available LLM model and route identifiers (`model.list`).
    OracleModels,
    /// Live installed extension identifiers (`ext.list`).
    Extensions,
}

impl ConfigSuggestionSource {
    /// Canonical lowercase label matching serde and `extension.toml`.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OracleModels => "oracle_models",
            Self::Extensions => "extensions",
        }
    }
}

/// Single-level acyclic visibility predicate referencing a non-secret, non-conditional controller field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigCondition {
    /// Controller field key declared earlier or elsewhere in `fields` (must not be `secret` or conditional).
    pub field: String,
    /// Visible when the controller field's effective value equals this exact value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub equals: Option<Value>,
    /// Visible when the controller field's effective value matches any element of this list.
    #[serde(rename = "in", default, skip_serializing_if = "Option::is_none")]
    pub in_values: Option<Vec<Value>>,
}

impl ConfigCondition {
    /// Evaluates whether this condition is satisfied given the controller's effective value.
    #[must_use]
    pub fn matches(&self, effective_controller_value: Option<&Value>) -> bool {
        if let Some(expected) = &self.equals {
            return effective_controller_value == Some(expected);
        }
        if let Some(allowed) = &self.in_values {
            return effective_controller_value.is_some_and(|val| allowed.iter().any(|a| a == val));
        }
        false
    }
}

/// Declarative specification of a single managed extension configuration field (`[[config.fields]]`).
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigFieldSpec {
    /// Canonical `snake_case` field key (`1..=64` ASCII `[a-z0-9_]`).
    pub key: String,
    /// Value type (`string`, `integer`, `number`, `boolean`, `enum`, `string_list`).
    #[serde(rename = "type")]
    pub field_type: ConfigFieldType,
    /// Optional human-readable label rendered by CLI wizards and UI forms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Optional concise help text explaining how this field is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Optional default value (forbidden when `secret == true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    /// Whether this field must have an effective value (or stored secret) whenever visible.
    #[serde(default)]
    pub required: bool,
    /// When `true`, stored encrypted in `ext.vault`, never echoed in `ext.config.get`, and masked in UIs.
    #[serde(default)]
    pub secret: bool,
    /// Advisory flag marking legacy fields retained for backward-compatible upgrades.
    #[serde(default)]
    pub deprecated: bool,
    /// Closed option list required for `type = "enum"` (forbidden on other types).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// Open advisory suggestions for `type = "string"` (never rejects custom values).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suggestions: Vec<String>,
    /// Optional dynamic host data source populating live advisory suggestions for `type = "string"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion_source: Option<ConfigSuggestionSource>,
    /// Optional inclusive lower bound for `integer` or `number` fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<Number>,
    /// Optional inclusive upper bound for `integer` or `number` fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<Number>,
    /// Optional minimum UTF-8 byte length for `string` fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_len: Option<usize>,
    /// Optional maximum UTF-8 byte length for `string` fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_len: Option<usize>,
    /// Optional maximum item count for `string_list` fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_items: Option<usize>,
    /// Optional 1-level visibility condition referencing a non-secret, non-conditional controller field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visible_when: Option<ConfigCondition>,
}

impl ConfigFieldSpec {
    /// Display title falling back to `self.key`.
    #[inline]
    #[must_use]
    pub fn display_title(&self) -> &str {
        self.title.as_deref().unwrap_or(self.key.as_str())
    }

    /// Validates a concrete JSON value against this field's type and constraints.
    pub fn validate_value(&self, value: &Value) -> Result<(), String> {
        match self.field_type {
            ConfigFieldType::String => self.validate_string_value(value),
            ConfigFieldType::Integer => self.validate_integer_value(value),
            ConfigFieldType::Number => self.validate_number_value(value),
            ConfigFieldType::Boolean => {
                if value.is_boolean() {
                    Ok(())
                } else {
                    Err(format!("field '{}' expects a boolean", self.key))
                }
            }
            ConfigFieldType::Enum => self.validate_enum_value(value),
            ConfigFieldType::StringList => self.validate_string_list_value(value),
        }
    }

    /// Parses a human CLI string value (`key=raw`) into a validated JSON [`Value`] matching this field.
    pub fn parse_cli_value(&self, raw: &str) -> Result<Value, String> {
        let value =
            match self.field_type {
                ConfigFieldType::String | ConfigFieldType::Enum => Value::String(raw.to_owned()),
                ConfigFieldType::Integer => {
                    let parsed = raw.trim().parse::<i64>().map_err(|_| {
                        format!("field '{}' expects an integer, got '{raw}'", self.key)
                    })?;
                    Value::Number(Number::from(parsed))
                }
                ConfigFieldType::Number => {
                    let parsed = raw.trim().parse::<f64>().map_err(|_| {
                        format!("field '{}' expects a number, got '{raw}'", self.key)
                    })?;
                    let num = Number::from_f64(parsed).ok_or_else(|| {
                        format!("field '{}' expects a finite number, got '{raw}'", self.key)
                    })?;
                    Value::Number(num)
                }
                ConfigFieldType::Boolean => match raw.trim().to_ascii_lowercase().as_str() {
                    "true" | "1" | "yes" | "on" => Value::Bool(true),
                    "false" | "0" | "no" | "off" => Value::Bool(false),
                    _ => {
                        return Err(format!(
                            "field '{}' expects a boolean (true/false), got '{raw}'",
                            self.key
                        ));
                    }
                },
                ConfigFieldType::StringList => parse_cli_string_list(&self.key, raw)?,
            };
        self.validate_value(&value)?;
        Ok(value)
    }

    fn validate_string_value(&self, value: &Value) -> Result<(), String> {
        let Some(s) = value.as_str() else {
            return Err(format!("field '{}' expects a string", self.key));
        };
        if self.secret && s.is_empty() {
            return Err(format!(
                "secret field '{}' must not be empty; use 'unset' to clear",
                self.key
            ));
        }
        let max_cap = if self.secret {
            MAX_EXT_CONFIG_SECRET_BYTES
        } else {
            MAX_EXT_CONFIG_STRING_BYTES
        };
        let effective_max = self.max_len.map_or(max_cap, |m| m.min(max_cap));
        if let Some(min_len) = self.min_len
            && s.len() < min_len
        {
            return Err(format!(
                "field '{}' length {} is below minimum {min_len} bytes",
                self.key,
                s.len()
            ));
        }
        if s.len() > effective_max {
            return Err(format!(
                "field '{}' length {} exceeds maximum {effective_max} bytes",
                self.key,
                s.len()
            ));
        }
        Ok(())
    }

    fn validate_integer_value(&self, value: &Value) -> Result<(), String> {
        let Some(n) = value.as_i64() else {
            return Err(format!("field '{}' expects a 64-bit integer", self.key));
        };
        if let Some(min_v) = self.min.as_ref().and_then(Number::as_i64)
            && n < min_v
        {
            return Err(format!(
                "field '{}' value {n} is below minimum {min_v}",
                self.key
            ));
        }
        if let Some(max_v) = self.max.as_ref().and_then(Number::as_i64)
            && n > max_v
        {
            return Err(format!(
                "field '{}' value {n} exceeds maximum {max_v}",
                self.key
            ));
        }
        Ok(())
    }

    fn validate_number_value(&self, value: &Value) -> Result<(), String> {
        let Some(n) = value.as_f64().filter(|v| v.is_finite()) else {
            return Err(format!("field '{}' expects a finite number", self.key));
        };
        if let Some(min_v) = self.min.as_ref().and_then(Number::as_f64)
            && n < min_v
        {
            return Err(format!(
                "field '{}' value {n} is below minimum {min_v}",
                self.key
            ));
        }
        if let Some(max_v) = self.max.as_ref().and_then(Number::as_f64)
            && n > max_v
        {
            return Err(format!(
                "field '{}' value {n} exceeds maximum {max_v}",
                self.key
            ));
        }
        Ok(())
    }

    fn validate_enum_value(&self, value: &Value) -> Result<(), String> {
        let Some(s) = value.as_str() else {
            return Err(format!("field '{}' expects an enum string", self.key));
        };
        if !self.options.iter().any(|opt| opt == s) {
            return Err(format!(
                "field '{}' value '{s}' is not one of [{}]",
                self.key,
                self.options.join(", ")
            ));
        }
        Ok(())
    }

    fn validate_string_list_value(&self, value: &Value) -> Result<(), String> {
        let Some(items) = value.as_array() else {
            return Err(format!("field '{}' expects a list of strings", self.key));
        };
        let effective_max = self.max_items.map_or(MAX_EXT_CONFIG_LIST_ITEMS, |m| {
            m.min(MAX_EXT_CONFIG_LIST_ITEMS)
        });
        if items.len() > effective_max {
            return Err(format!(
                "field '{}' has {} items (maximum {effective_max})",
                self.key,
                items.len()
            ));
        }
        for (idx, item) in items.iter().enumerate() {
            let Some(s) = item.as_str() else {
                return Err(format!("field '{}' item #{idx} must be a string", self.key));
            };
            if s.len() > MAX_EXT_CONFIG_LIST_ITEM_BYTES {
                return Err(format!(
                    "field '{}' item #{idx} exceeds {MAX_EXT_CONFIG_LIST_ITEM_BYTES} bytes",
                    self.key
                ));
            }
        }
        Ok(())
    }
}

fn parse_cli_string_list(key: &str, raw: &str) -> Result<Value, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Value::Array(Vec::new()));
    }
    if trimmed.starts_with('[') {
        let parsed: Value = serde_json::from_str(trimmed)
            .map_err(|err| format!("field '{key}' invalid JSON string list: {err}"))?;
        if !parsed.is_array() {
            return Err(format!("field '{key}' expects a JSON array of strings"));
        }
        return Ok(parsed);
    }
    let items = trimmed
        .split(',')
        .map(|part| Value::String(part.trim().to_owned()))
        .collect();
    Ok(Value::Array(items))
}

const fn default_config_schema_version() -> u32 {
    DEFAULT_EXTENSION_CONFIG_SCHEMA_VERSION
}

/// Declarative `[config]` section inside `extension.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionConfigSchema {
    /// Extension-defined config schema version (`>= 1`, default `1`) for lazy upcasting.
    #[serde(default = "default_config_schema_version")]
    pub schema_version: u32,
    /// Reload strategy applied to a running extension when config changes (`hot` default).
    #[serde(default)]
    pub reload: ConfigReloadMode,
    /// Optional `<namespace>.<action>` Control Plane RPC owned by this extension (inside its own
    /// `control_provide`) invoked by `ext.config.test` for asynchronous connectivity probing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_action: Option<String>,
    /// Ordered declarative configuration field specifications (`[[config.fields]]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<ConfigFieldSpec>,
}

impl Default for ExtensionConfigSchema {
    fn default() -> Self {
        Self {
            schema_version: DEFAULT_EXTENSION_CONFIG_SCHEMA_VERSION,
            reload: ConfigReloadMode::Hot,
            test_action: None,
            fields: Vec::new(),
        }
    }
}

/// Pure result of evaluating an [`ExtensionConfigSchema`] against stored values and set secret keys.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigEvaluation {
    /// Keys of currently visible fields (satisfying `visible_when`, or unconditional).
    pub visible_fields: BTreeSet<String>,
    /// Resolved active non-secret values (defaults applied; hidden conditional fields omitted).
    pub effective_values: BTreeMap<String, Value>,
    /// Keys of currently visible `required` fields missing a stored value/secret and default,
    /// ordered strictly by `schema.fields` declaration order.
    pub missing_required: Vec<String>,
    /// Stored non-secret or secret keys not present in the current `schema.fields` (preserved across
    /// upgrades for backward compatibility and removable via `unset`).
    pub unknown_stored_keys: Vec<String>,
}

/// Validated, cleanly partitioned Delta Patch ready for atomic host persistence.
#[derive(Default)]
pub struct ValidatedConfigPatch {
    /// Non-secret key updates to write into `StateStore`.
    pub non_secret_set: BTreeMap<String, Value>,
    /// Secret key updates to encrypt into `ext.vault` (zeroized on drop).
    pub secret_set: BTreeMap<String, String>,
    /// Non-secret keys (including legacy unknown keys) to delete from `StateStore`.
    pub non_secret_unset: BTreeSet<String>,
    /// Secret keys (including legacy unknown keys) to delete from `ext.vault`.
    pub secret_unset: BTreeSet<String>,
}

impl fmt::Debug for ValidatedConfigPatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ValidatedConfigPatch")
            .field(
                "non_secret_set_keys",
                &self.non_secret_set.keys().collect::<Vec<_>>(),
            )
            .field(
                "secret_set_keys",
                &self.secret_set.keys().collect::<Vec<_>>(),
            )
            .field("non_secret_unset", &self.non_secret_unset)
            .field("secret_unset", &self.secret_unset)
            .finish()
    }
}

impl Drop for ValidatedConfigPatch {
    fn drop(&mut self) {
        for val in self.secret_set.values_mut() {
            val.zeroize();
        }
    }
}

impl ValidatedConfigPatch {
    /// Returns `true` when this patch makes zero mutations.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.non_secret_set.is_empty()
            && self.secret_set.is_empty()
            && self.non_secret_unset.is_empty()
            && self.secret_unset.is_empty()
    }
}

impl ExtensionConfigSchema {
    /// Returns `true` when no fields, custom reload mode, or test action are declared.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
            && self.schema_version == DEFAULT_EXTENSION_CONFIG_SCHEMA_VERSION
            && self.reload == ConfigReloadMode::Hot
            && self.test_action.is_none()
    }

    /// Looks up a declared field specification by key.
    #[must_use]
    pub fn field(&self, key: &str) -> Option<&ConfigFieldSpec> {
        self.fields.iter().find(|f| f.key == key)
    }

    /// Validates all schema invariants against the extension's declared `control_provide` and `upcalls`.
    pub fn validate(
        &self,
        control_provide: &BTreeSet<String>,
        upcalls: &BTreeSet<UpcallKind>,
    ) -> Result<(), String> {
        if self.schema_version == 0 {
            return Err("config.schema_version must be >= 1".to_owned());
        }
        if self.fields.len() > MAX_EXT_CONFIG_FIELDS {
            return Err(format!(
                "config declares {} fields (maximum {MAX_EXT_CONFIG_FIELDS})",
                self.fields.len()
            ));
        }
        if let Some(action) = &self.test_action {
            validate_test_action(action, control_provide, upcalls)?;
        }

        let mut by_key: BTreeMap<&str, &ConfigFieldSpec> = BTreeMap::new();
        for field in &self.fields {
            validate_field_standalone(field)?;
            if by_key.insert(field.key.as_str(), field).is_some() {
                return Err(format!("duplicate config field key '{}'", field.key));
            }
        }

        for field in &self.fields {
            if let Some(cond) = &field.visible_when {
                validate_condition(field, cond, &by_key)?;
            }
        }
        Ok(())
    }

    /// Resolves `test_action` (`"$self.<action>"` or `"$self-<suffix>.<action>"`) against a
    /// concrete mounted `instance_id` into `"<bound_namespace>.<action>"`.
    pub fn resolve_test_action(&self, instance_id: &ExtensionId) -> Result<Option<String>, String> {
        let Some(template) = &self.test_action else {
            return Ok(None);
        };
        let Some((ns_template, act)) = template.split_once('.') else {
            return Err(format!(
                "config.test_action '{template}' must be '$self.<action>' or '$self-<suffix>.<action>'"
            ));
        };
        if !is_valid_control_action(act) {
            return Err(format!(
                "config.test_action '{template}' has invalid Control Plane action '{act}'"
            ));
        }
        let bound_ns = resolve_self_namespace_template(ns_template, instance_id)?;
        Ok(Some(format!("{bound_ns}.{act}")))
    }

    /// Evaluates visibility, effective non-secret values, missing required fields, and unknown legacy keys.
    #[must_use]
    pub fn evaluate(
        &self,
        stored_values: &BTreeMap<String, Value>,
        set_secret_keys: &BTreeSet<String>,
    ) -> ConfigEvaluation {
        // Pass 1: resolve unconditional controller fields (1-level acyclicity guaranteed by `validate`).
        let mut controller_values: BTreeMap<&str, &Value> = BTreeMap::new();
        for field in &self.fields {
            if field.visible_when.is_none()
                && !field.secret
                && let Some(val) = stored_values.get(&field.key).or(field.default.as_ref())
            {
                controller_values.insert(field.key.as_str(), val);
            }
        }

        // Pass 2: evaluate visibility, effective values, and ordered missing_required.
        let mut eval = ConfigEvaluation::default();
        let mut known_keys: BTreeSet<&str> = BTreeSet::new();
        for field in &self.fields {
            known_keys.insert(field.key.as_str());
            let visible = match &field.visible_when {
                None => true,
                Some(cond) => cond.matches(controller_values.get(cond.field.as_str()).copied()),
            };
            if !visible {
                continue;
            }
            eval.visible_fields.insert(field.key.clone());
            if field.secret {
                if field.required && !set_secret_keys.contains(&field.key) {
                    eval.missing_required.push(field.key.clone());
                }
            } else if let Some(val) = stored_values.get(&field.key).or(field.default.as_ref()) {
                eval.effective_values.insert(field.key.clone(), val.clone());
            } else if field.required {
                eval.missing_required.push(field.key.clone());
            }
        }

        let mut unknown: BTreeSet<String> = BTreeSet::new();
        for key in stored_values.keys() {
            if !known_keys.contains(key.as_str()) {
                unknown.insert(key.clone());
            }
        }
        for key in set_secret_keys {
            if !known_keys.contains(key.as_str()) {
                unknown.insert(key.clone());
            }
        }
        eval.unknown_stored_keys = unknown.into_iter().collect();
        eval
    }

    /// Validates a Delta Patch request atomically and splits it into non-secret vs secret updates.
    pub fn validate_patch(
        &self,
        req: &ExtensionConfigPatchRequest,
        existing_non_secret_keys: &BTreeSet<String>,
        existing_secret_keys: &BTreeSet<String>,
    ) -> Result<ValidatedConfigPatch, String> {
        for key in &req.unset {
            if req.set.contains_key(key) {
                return Err(format!(
                    "field '{key}' cannot appear in both 'set' and 'unset'"
                ));
            }
        }

        let mut patch = ValidatedConfigPatch::default();
        for (key, value) in &req.set {
            let field = self
                .field(key)
                .ok_or_else(|| format!("unknown config field '{key}'"))?;
            field.validate_value(value)?;
            if field.secret {
                let raw = value
                    .as_str()
                    .ok_or_else(|| format!("secret field '{key}' expects a string"))?;
                patch.secret_set.insert(key.clone(), raw.to_owned());
            } else {
                patch.non_secret_set.insert(key.clone(), value.clone());
            }
        }

        for key in &req.unset {
            if let Some(field) = self.field(key) {
                if field.secret {
                    patch.secret_unset.insert(key.clone());
                } else {
                    patch.non_secret_unset.insert(key.clone());
                }
            } else {
                // Allow pruning legacy unknown keys persisted from an older extension version.
                let mut found = false;
                if existing_non_secret_keys.contains(key) {
                    patch.non_secret_unset.insert(key.clone());
                    found = true;
                }
                if existing_secret_keys.contains(key) {
                    patch.secret_unset.insert(key.clone());
                    found = true;
                }
                if !found {
                    return Err(format!("unknown config field '{key}'"));
                }
            }
        }
        Ok(patch)
    }
}

fn validate_test_action(
    action: &str,
    control_provide: &BTreeSet<String>,
    upcalls: &BTreeSet<UpcallKind>,
) -> Result<(), String> {
    if !upcalls.contains(&UpcallKind::Control) {
        return Err(format!(
            "config.test_action '{action}' requires 'control' in permissions.upcalls"
        ));
    }
    let Some((ns_template, act)) = action.split_once('.') else {
        return Err(format!(
            "config.test_action '{action}' must be '$self.<action>' or '$self-<suffix>.<action>'"
        ));
    };
    if !is_valid_self_namespace_template(ns_template) || !is_valid_control_action(act) {
        return Err(format!(
            "config.test_action '{action}' must use '$self' or '$self-<suffix>' followed by a valid Control Plane action"
        ));
    }
    if !control_provide.contains(ns_template) {
        return Err(format!(
            "config.test_action '{action}' targets namespace template '{ns_template}' not declared in permissions.control_provide"
        ));
    }
    Ok(())
}

fn validate_field_standalone(field: &ConfigFieldSpec) -> Result<(), String> {
    if !is_valid_config_field_key(&field.key) {
        return Err(format!(
            "invalid config field key '{}' (expected 1..={MAX_EXT_CONFIG_KEY_LEN} ASCII snake_case [a-z0-9_])",
            field.key
        ));
    }
    if let Some(title) = &field.title
        && (title.trim().is_empty() || title.len() > MAX_EXT_CONFIG_META_BYTES)
    {
        return Err(format!(
            "config field '{}' title must be 1..={MAX_EXT_CONFIG_META_BYTES} non-whitespace bytes",
            field.key
        ));
    }
    if let Some(desc) = &field.description
        && desc.len() > MAX_EXT_CONFIG_META_BYTES
    {
        return Err(format!(
            "config field '{}' description exceeds {MAX_EXT_CONFIG_META_BYTES} bytes",
            field.key
        ));
    }

    validate_field_secret_rules(field)?;
    validate_field_type_constraints(field)?;

    if let Some(default_val) = &field.default {
        field
            .validate_value(default_val)
            .map_err(|err| format!("invalid default for config field '{}': {err}", field.key))?;
    }
    Ok(())
}

fn validate_field_secret_rules(field: &ConfigFieldSpec) -> Result<(), String> {
    if !field.secret {
        return Ok(());
    }
    if field.field_type != ConfigFieldType::String {
        return Err(format!(
            "config field '{}': secret = true is only permitted on type = \"string\"",
            field.key
        ));
    }
    if field.default.is_some() {
        return Err(format!(
            "config field '{}': secret fields must not declare a static default",
            field.key
        ));
    }
    if !field.suggestions.is_empty() || field.suggestion_source.is_some() {
        return Err(format!(
            "config field '{}': secret fields must not declare suggestions or suggestion_source",
            field.key
        ));
    }
    Ok(())
}

fn validate_field_type_constraints(field: &ConfigFieldSpec) -> Result<(), String> {
    reject_unsupported_constraints(field)?;
    match field.field_type {
        ConfigFieldType::Enum => validate_enum_constraints(field),
        ConfigFieldType::String => validate_string_constraints(field),
        ConfigFieldType::Integer => validate_integer_constraints(field),
        ConfigFieldType::Number => validate_number_constraints(field),
        ConfigFieldType::Boolean => Ok(()),
        ConfigFieldType::StringList => validate_string_list_constraints(field),
    }
}

fn validate_enum_constraints(field: &ConfigFieldSpec) -> Result<(), String> {
    if field.options.is_empty() || field.options.len() > MAX_EXT_CONFIG_OPTIONS {
        return Err(format!(
            "enum config field '{}' must declare 1..={MAX_EXT_CONFIG_OPTIONS} options",
            field.key
        ));
    }
    let mut seen = BTreeSet::new();
    for opt in &field.options {
        if opt.trim().is_empty() || opt.len() > MAX_EXT_CONFIG_META_BYTES {
            return Err(format!(
                "enum config field '{}' has invalid option '{opt}'",
                field.key
            ));
        }
        if !seen.insert(opt.as_str()) {
            return Err(format!(
                "enum config field '{}' has duplicate option '{opt}'",
                field.key
            ));
        }
    }
    Ok(())
}

fn validate_string_constraints(field: &ConfigFieldSpec) -> Result<(), String> {
    if field.suggestions.len() > MAX_EXT_CONFIG_SUGGESTIONS {
        return Err(format!(
            "string config field '{}' exceeds {MAX_EXT_CONFIG_SUGGESTIONS} suggestions",
            field.key
        ));
    }
    let max_cap = if field.secret {
        MAX_EXT_CONFIG_SECRET_BYTES
    } else {
        MAX_EXT_CONFIG_STRING_BYTES
    };
    if let Some(max_len) = field.max_len
        && max_len > max_cap
    {
        return Err(format!(
            "string config field '{}' max_len {max_len} exceeds ceiling {max_cap}",
            field.key
        ));
    }
    if let (Some(min_l), Some(max_l)) = (field.min_len, field.max_len)
        && min_l > max_l
    {
        return Err(format!(
            "string config field '{}' min_len ({min_l}) > max_len ({max_l})",
            field.key
        ));
    }
    Ok(())
}

fn validate_integer_constraints(field: &ConfigFieldSpec) -> Result<(), String> {
    if let Some(min) = &field.min
        && min.as_i64().is_none()
    {
        return Err(format!(
            "integer config field '{}' min must be a 64-bit integer",
            field.key
        ));
    }
    if let Some(max) = &field.max
        && max.as_i64().is_none()
    {
        return Err(format!(
            "integer config field '{}' max must be a 64-bit integer",
            field.key
        ));
    }
    if let (Some(min), Some(max)) = (
        field.min.as_ref().and_then(Number::as_i64),
        field.max.as_ref().and_then(Number::as_i64),
    ) && min > max
    {
        return Err(format!(
            "integer config field '{}' min ({min}) > max ({max})",
            field.key
        ));
    }
    Ok(())
}

fn validate_number_constraints(field: &ConfigFieldSpec) -> Result<(), String> {
    if let (Some(min), Some(max)) = (
        field.min.as_ref().and_then(Number::as_f64),
        field.max.as_ref().and_then(Number::as_f64),
    ) && min > max
    {
        return Err(format!(
            "number config field '{}' min ({min}) > max ({max})",
            field.key
        ));
    }
    Ok(())
}

fn validate_string_list_constraints(field: &ConfigFieldSpec) -> Result<(), String> {
    if let Some(max_items) = field.max_items
        && (max_items == 0 || max_items > MAX_EXT_CONFIG_LIST_ITEMS)
    {
        return Err(format!(
            "string_list config field '{}' max_items must be 1..={MAX_EXT_CONFIG_LIST_ITEMS}",
            field.key
        ));
    }
    Ok(())
}

fn reject_unsupported_constraints(field: &ConfigFieldSpec) -> Result<(), String> {
    if field.field_type != ConfigFieldType::Enum && !field.options.is_empty() {
        return Err(format!(
            "config field '{}': 'options' is only valid on type = \"enum\"",
            field.key
        ));
    }
    if field.field_type != ConfigFieldType::String
        && (!field.suggestions.is_empty() || field.suggestion_source.is_some())
    {
        return Err(format!(
            "config field '{}': 'suggestions'/'suggestion_source' is only valid on type = \"string\"",
            field.key
        ));
    }
    if !matches!(
        field.field_type,
        ConfigFieldType::Integer | ConfigFieldType::Number
    ) && (field.min.is_some() || field.max.is_some())
    {
        return Err(format!(
            "config field '{}': 'min'/'max' is only valid on integer/number fields",
            field.key
        ));
    }
    if field.field_type != ConfigFieldType::String
        && (field.min_len.is_some() || field.max_len.is_some())
    {
        return Err(format!(
            "config field '{}': 'min_len'/'max_len' is only valid on type = \"string\"",
            field.key
        ));
    }
    if field.field_type != ConfigFieldType::StringList && field.max_items.is_some() {
        return Err(format!(
            "config field '{}': 'max_items' is only valid on type = \"string_list\"",
            field.key
        ));
    }
    Ok(())
}

fn validate_condition(
    field: &ConfigFieldSpec,
    cond: &ConfigCondition,
    by_key: &BTreeMap<&str, &ConfigFieldSpec>,
) -> Result<(), String> {
    if cond.field == field.key {
        return Err(format!(
            "config field '{}' visible_when cannot reference itself",
            field.key
        ));
    }
    let Some(&controller) = by_key.get(cond.field.as_str()) else {
        return Err(format!(
            "config field '{}' visible_when references unknown field '{}'",
            field.key, cond.field
        ));
    };
    if controller.secret {
        return Err(format!(
            "config field '{}' visible_when cannot reference secret field '{}'",
            field.key, controller.key
        ));
    }
    if controller.visible_when.is_some() {
        return Err(format!(
            "config field '{}' visible_when cannot chain onto conditional field '{}' (max depth 1)",
            field.key, controller.key
        ));
    }
    if !controller.field_type.can_control_visibility() {
        return Err(format!(
            "config field '{}' visible_when controller '{}' must be enum, string, or boolean",
            field.key, controller.key
        ));
    }
    match (&cond.equals, &cond.in_values) {
        (Some(eq_val), None) => controller.validate_value(eq_val).map_err(|err| {
            format!(
                "config field '{}' visible_when.equals invalid for controller '{}': {err}",
                field.key, controller.key
            )
        }),
        (None, Some(list)) => {
            if list.is_empty() || list.len() > MAX_EXT_CONFIG_COND_IN {
                return Err(format!(
                    "config field '{}' visible_when.in must contain 1..={MAX_EXT_CONFIG_COND_IN} values",
                    field.key
                ));
            }
            for item in list {
                controller.validate_value(item).map_err(|err| {
                    format!(
                        "config field '{}' visible_when.in invalid for controller '{}': {err}",
                        field.key, controller.key
                    )
                })?;
            }
            Ok(())
        }
        _ => Err(format!(
            "config field '{}' visible_when must set exactly one of 'equals' or 'in'",
            field.key
        )),
    }
}

/// Redacted status metadata for a `secret = true` configuration field (never exposes plaintext).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretFieldStatus {
    /// `true` when a non-empty encrypted value is currently stored in `ext.vault`.
    pub is_set: bool,
    /// Unix epoch milliseconds when this secret was last updated, if set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at_ms: Option<i64>,
}

/// Complete redacted operator view returned by Control Plane `"ext.config.get"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionConfigView {
    /// Target extension identifier.
    pub extension_id: ExtensionId,
    /// Schema version declared by the active manifest.
    pub schema_version: u32,
    /// Monotonic configuration revision incremented on every applied patch.
    pub revision: u64,
    /// Unix epoch milliseconds of the most recent config mutation, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at_ms: Option<i64>,
    /// Authoritative declarative `[config]` schema from the installed `extension.toml`.
    pub schema: ExtensionConfigSchema,
    /// Explicitly stored non-secret values for currently known fields.
    #[serde(default)]
    pub values: BTreeMap<String, Value>,
    /// Effective active non-secret values (defaults applied; hidden conditional fields omitted).
    #[serde(default)]
    pub effective_values: BTreeMap<String, Value>,
    /// Redacted presence/timestamp metadata for every `secret = true` field (never plaintext).
    #[serde(default)]
    pub secrets: BTreeMap<String, SecretFieldStatus>,
    /// Visible required field keys currently missing a value or secret (in schema order).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_required: Vec<String>,
    /// Legacy persisted keys no longer declared by the active manifest (removable via `unset`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unknown_stored_keys: Vec<String>,
    /// Live host-resolved advisory suggestion lists keyed by [`ConfigSuggestionSource`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub resolved_sources: BTreeMap<ConfigSuggestionSource, Vec<String>>,
}

/// Atomic Delta Patch request payload for Control Plane `"ext.config.patch"`.
///
/// Implements a redacted [`fmt::Debug`] so secret values inside `set` are never written to logs.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionConfigPatchRequest {
    /// Target installed extension identifier.
    pub id: ExtensionId,
    /// Non-secret or secret fields to insert or update (omitted keys remain untouched).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub set: BTreeMap<String, Value>,
    /// Declared or legacy keys to remove (reverting to default or unset).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub unset: BTreeSet<String>,
}

impl fmt::Debug for ExtensionConfigPatchRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExtensionConfigPatchRequest")
            .field("id", &self.id)
            .field("set_keys", &self.set.keys().collect::<Vec<_>>())
            .field("unset", &self.unset)
            .finish()
    }
}

/// Lifecycle side-effect performed by `ExtensionHost` after persisting an `"ext.config.patch"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigApplyAction {
    /// Running extension received a live `ExtensionServerFrame::ConfigChanged` push.
    HotNotified,
    /// Running or degraded extension was restarted cleanly to apply updated configuration.
    Restarted,
    /// Extension transitioned from `NeedsConfig` / `Failed` and started cleanly.
    Started,
    /// Running extension was gracefully stopped and moved to `NeedsConfig` due to missing required fields.
    StoppedForConfig,
    /// Config persisted while extension remained `Disabled` or `NeedsConfig`.
    SavedInactive,
    /// Patch contained zero effective changes.
    NoOp,
}

impl ConfigApplyAction {
    /// Canonical lowercase label matching serde wire representation.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HotNotified => "hot_notified",
            Self::Restarted => "restarted",
            Self::Started => "started",
            Self::StoppedForConfig => "stopped_for_config",
            Self::SavedInactive => "saved_inactive",
            Self::NoOp => "no_op",
        }
    }
}

/// Outcome returned by Control Plane `"ext.config.patch"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionConfigPatchResult {
    /// Updated redacted configuration view.
    pub config: ExtensionConfigView,
    /// Updated extension runtime summary (reflecting auto-start, stop, or bumped `config_revision`).
    pub extension: ExtensionSummary,
    /// Exact runtime reconciliation action taken by `ExtensionHost`.
    pub applied: ConfigApplyAction,
}

/// Request payload for Control Plane `"ext.config.test"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionConfigTestRequest {
    /// Target installed extension identifier.
    pub id: ExtensionId,
}

/// Standardized connectivity/semantic probe report returned by Control Plane `"ext.config.test"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionConfigTestResult {
    /// `true` when the extension's `test_action` reported healthy connectivity.
    pub ok: bool,
    /// Measured end-to-end probe duration in milliseconds.
    pub latency_ms: u64,
    /// Human-readable diagnostic summary.
    pub message: String,
    /// Optional structured probe payload returned by the extension's `test_action`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

/// Decrypted runtime configuration snapshot returned exclusively to an extension itself via `"ext.config.self"`.
///
/// - Hidden conditional fields are omitted from both `values` and `secrets`.
/// - Implements redacted [`fmt::Debug`] (secret key names only, never values) and `Drop` zeroization.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionConfigSnapshot {
    /// Authoritative extension identifier (`""` for empty default snapshot before initial fetch).
    #[serde(default)]
    pub extension_id: String,
    /// Active manifest config schema version.
    #[serde(default = "default_config_schema_version")]
    pub schema_version: u32,
    /// Monotonic configuration revision (`0` when unconfigured/empty).
    #[serde(default)]
    pub revision: u64,
    /// Effective active non-secret values (defaults applied; hidden conditional fields omitted).
    #[serde(default)]
    pub values: BTreeMap<String, Value>,
    /// Decrypted active secret values for this extension ONLY (hidden conditional fields omitted).
    #[serde(default)]
    pub secrets: BTreeMap<String, String>,
}

impl fmt::Debug for ExtensionConfigSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExtensionConfigSnapshot")
            .field("extension_id", &self.extension_id)
            .field("schema_version", &self.schema_version)
            .field("revision", &self.revision)
            .field("values", &self.values)
            .field("secret_keys", &self.secrets.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl Drop for ExtensionConfigSnapshot {
    fn drop(&mut self) {
        for val in self.secrets.values_mut() {
            val.zeroize();
        }
    }
}

impl ExtensionConfigSnapshot {
    /// Returns a raw non-secret JSON [`Value`] by field key.
    #[inline]
    #[must_use]
    pub fn raw(&self, key: &str) -> Option<&Value> {
        self.values.get(key)
    }

    /// Returns a non-secret `string` or `enum` field value by key.
    #[inline]
    #[must_use]
    pub fn str(&self, key: &str) -> Option<&str> {
        self.values.get(key).and_then(Value::as_str)
    }

    /// Returns a non-secret `integer` field value by key.
    #[inline]
    #[must_use]
    pub fn i64(&self, key: &str) -> Option<i64> {
        self.values.get(key).and_then(Value::as_i64)
    }

    /// Returns a non-secret `number` field value by key.
    #[inline]
    #[must_use]
    pub fn f64(&self, key: &str) -> Option<f64> {
        self.values.get(key).and_then(Value::as_f64)
    }

    /// Returns a non-secret `boolean` field value by key.
    #[inline]
    #[must_use]
    pub fn bool(&self, key: &str) -> Option<bool> {
        self.values.get(key).and_then(Value::as_bool)
    }

    /// Returns a non-secret `string_list` field value by key.
    #[must_use]
    pub fn string_list(&self, key: &str) -> Option<Vec<&str>> {
        self.values
            .get(key)
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_str).collect())
    }

    /// Returns a decrypted `secret = true` field value by key.
    #[inline]
    #[must_use]
    pub fn secret(&self, key: &str) -> Option<&str> {
        self.secrets.get(key).map(String::as_str)
    }
}
