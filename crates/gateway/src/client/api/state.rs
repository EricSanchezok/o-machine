// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `state.{get,set,cas,delete,scan}` domain sub-client with keyset cursor pagination.

use proto::Value;
use proto::control::{StateEntry, StateScanPage};
use serde_json::{Map, json};

use super::{decode_field, decode_value};
use crate::client::OMachineClient;
use crate::error::Result;

const SCAN_ALL_PAGE_SIZE: usize = 500;

/// Zero-cost borrowed sub-client for `StateStore` RPCs (`state.*`).
#[derive(Debug, Clone, Copy)]
pub struct StateApi<'a>(pub(super) &'a OMachineClient);

impl StateApi<'_> {
    /// Reads a JSON value from `StateStore` by `key` (`"state.get"`).
    pub async fn get(&self, key: &str) -> Result<Option<Value>> {
        let payload = self
            .0
            .control_ok("state.get", json!({ "key": key }))
            .await?;
        decode_field("state.get", payload, "value")
    }

    /// Writes or replaces a JSON value in `StateStore` (`"state.set"`).
    pub async fn set(&self, key: &str, value: Value) -> Result<()> {
        let _ = self
            .0
            .control_ok("state.set", json!({ "key": key, "value": value }))
            .await?;
        Ok(())
    }

    /// Atomically compares and swaps a key in `StateStore` (`"state.cas"`).
    pub async fn cas(&self, key: &str, expected: Option<Value>, next: Value) -> Result<bool> {
        let mut req = Map::new();
        req.insert("key".to_owned(), json!(key));
        if let Some(exp) = expected {
            req.insert("expected".to_owned(), exp);
        }
        req.insert("next".to_owned(), next);
        let payload = self.0.control_ok("state.cas", Value::Object(req)).await?;
        decode_field("state.cas", payload, "applied")
    }

    /// Deletes a key from `StateStore` (`"state.delete"`).
    pub async fn delete(&self, key: &str) -> Result<()> {
        let _ = self
            .0
            .control_ok("state.delete", json!({ "key": key }))
            .await?;
        Ok(())
    }

    /// Scans one keyset-paginated slice of `StateStore` entries matching `prefix` (`"state.scan"`).
    pub async fn scan(
        &self,
        prefix: &str,
        after_key: Option<&str>,
        limit: Option<usize>,
    ) -> Result<StateScanPage> {
        let mut req = Map::new();
        req.insert("prefix".to_owned(), json!(prefix));
        if let Some(cursor) = after_key {
            req.insert("after_key".to_owned(), json!(cursor));
        }
        if let Some(limit) = limit {
            req.insert("limit".to_owned(), json!(limit));
        }
        let payload = self.0.control_ok("state.scan", Value::Object(req)).await?;
        decode_value("state.scan", payload)
    }

    /// Drains all `StateStore` entries matching `prefix` across arbitrary page counts using true
    /// keyset cursor pagination (`after_key` / `next_cursor`).
    pub async fn scan_all(&self, prefix: &str) -> Result<Vec<StateEntry>> {
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let page = self
                .scan(prefix, cursor.as_deref(), Some(SCAN_ALL_PAGE_SIZE))
                .await?;
            let page_empty = page.entries.is_empty();
            all.extend(page.entries);
            if !page.has_more || page_empty {
                break;
            }
            let Some(next) = page.next_cursor else {
                break;
            };
            if cursor.as_deref() == Some(next.as_str()) {
                break;
            }
            cursor = Some(next);
        }
        Ok(all)
    }
}
