// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `secret.{get,set,cas,delete,list_keys}` host secret vault domain sub-client.

use proto::Value;
use serde_json::{Map, json};

use super::decode_field;
use crate::client::OMachineClient;
use crate::error::Result;

/// Zero-cost borrowed sub-client for host `SecretStore` RPCs (`secret.*`).
#[derive(Debug, Clone, Copy)]
pub struct SecretsApi<'a>(pub(super) &'a OMachineClient);

impl SecretsApi<'_> {
    /// Reads a secret value from the host `SecretStore` (`"secret.get"`).
    ///
    /// Extension tokens pass `namespace: None` (server auto-scopes to their `extension_id`).
    pub async fn get(&self, namespace: Option<&str>, key: &str) -> Result<Option<String>> {
        let payload = self
            .0
            .control_ok("secret.get", build_secret_req(namespace, Some(key), None))
            .await?;
        decode_field("secret.get", payload, "value")
    }

    /// Writes or replaces a secret value in the host `SecretStore` (`"secret.set"`).
    pub async fn set(&self, namespace: Option<&str>, key: &str, value: &str) -> Result<()> {
        let _ = self
            .0
            .control_ok(
                "secret.set",
                build_secret_req(namespace, Some(key), Some(value)),
            )
            .await?;
        Ok(())
    }

    /// Atomically updates or deletes a secret iff the stored value matches `expected` (`"secret.cas"`).
    pub async fn compare_and_set(
        &self,
        namespace: Option<&str>,
        key: &str,
        expected: Option<&str>,
        next: Option<&str>,
    ) -> Result<bool> {
        let mut map = Map::new();
        if let Some(ns) = namespace {
            map.insert("namespace".to_owned(), json!(ns));
        }
        map.insert("key".to_owned(), json!(key));
        map.insert("expected".to_owned(), json!(expected));
        map.insert("value".to_owned(), json!(next));
        let payload = self.0.control_ok("secret.cas", Value::Object(map)).await?;
        decode_field("secret.cas", payload, "swapped")
    }

    /// Deletes a secret from the host `SecretStore`, returning `true` when it existed (`"secret.delete"`).
    pub async fn delete(&self, namespace: Option<&str>, key: &str) -> Result<bool> {
        let payload = self
            .0
            .control_ok(
                "secret.delete",
                build_secret_req(namespace, Some(key), None),
            )
            .await?;
        decode_field("secret.delete", payload, "removed")
    }

    /// Lists sorted secret key names stored in `namespace` without revealing values (`"secret.list_keys"`).
    pub async fn list_keys(&self, namespace: Option<&str>) -> Result<Vec<String>> {
        let payload = self
            .0
            .control_ok("secret.list_keys", build_secret_req(namespace, None, None))
            .await?;
        decode_field("secret.list_keys", payload, "keys")
    }
}

fn build_secret_req(namespace: Option<&str>, key: Option<&str>, value: Option<&str>) -> Value {
    let mut map = Map::new();
    if let Some(ns) = namespace {
        map.insert("namespace".to_owned(), json!(ns));
    }
    if let Some(key) = key {
        map.insert("key".to_owned(), json!(key));
    }
    if let Some(value) = value {
        map.insert("value".to_owned(), json!(value));
    }
    Value::Object(map)
}
