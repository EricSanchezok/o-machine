// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure-RAM [`StateStore`] backed by a lexicographically ordered `BTreeMap` supporting
//! linearizable `compare_and_set` and `O(log N)` prefix scans.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::RwLock;

use async_trait::async_trait;
use kernel::store::StateStore;
use proto::Value;

use super::{read_lock, write_lock};

/// Pure-RAM, concurrency-safe implementation of [`StateStore`].
#[derive(Default)]
pub struct InMemoryStateStore {
    kv: RwLock<BTreeMap<String, Value>>,
}

impl InMemoryStateStore {
    /// Creates an empty [`InMemoryStateStore`].
    pub fn new() -> Self {
        Self::default()
    }
}

impl fmt::Debug for InMemoryStateStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let map = read_lock(&self.kv);
        f.debug_struct("InMemoryStateStore")
            .field("keys", &map.len())
            .finish()
    }
}

#[async_trait]
impl StateStore for InMemoryStateStore {
    async fn get(&self, key: &str) -> kernel::Result<Option<Value>> {
        Ok(read_lock(&self.kv).get(key).cloned())
    }

    async fn set(&self, key: &str, value: Value) -> kernel::Result<()> {
        write_lock(&self.kv).insert(key.to_owned(), value);
        Ok(())
    }

    async fn compare_and_set(
        &self,
        key: &str,
        expected: Option<&Value>,
        next: Value,
    ) -> kernel::Result<bool> {
        let mut map = write_lock(&self.kv);
        if map.get(key) != expected {
            return Ok(false);
        }
        map.insert(key.to_owned(), next);
        Ok(true)
    }

    async fn delete(&self, key: &str) -> kernel::Result<()> {
        write_lock(&self.kv).remove(key);
        Ok(())
    }

    async fn scan_after(
        &self,
        prefix: &str,
        after_key: Option<&str>,
        limit: usize,
    ) -> kernel::Result<Vec<(String, Value)>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let map = read_lock(&self.kv);
        let iter = match after_key {
            Some(cursor) if cursor >= prefix => map.range::<str, _>((
                std::ops::Bound::Excluded(cursor),
                std::ops::Bound::Unbounded,
            )),
            _ => map.range::<str, _>((
                std::ops::Bound::Included(prefix),
                std::ops::Bound::Unbounded,
            )),
        };
        Ok(iter
            .take_while(|(k, _)| k.starts_with(prefix))
            .take(limit)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect())
    }
}
