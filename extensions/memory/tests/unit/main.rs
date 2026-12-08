// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Modular unit test harness for `om-ext-memory`.

mod acl_resolver;
mod backfill;
mod bank_and_config;
#[cfg(feature = "client")]
mod cli_ui;
mod dreamer;
mod model_hub;
mod recall_engine;
mod sqlite_backend;
mod warm_observer;

use async_trait::async_trait;
use om_ext_memory::{Embedder, ProviderStatus, Reranker, Result as MemoryResult};

pub(crate) struct DisabledEmbedder;

#[async_trait]
impl Embedder for DisabledEmbedder {
    fn model_id(&self) -> &'static str {
        "none"
    }
    fn dim(&self) -> usize {
        0
    }
    fn status(&self) -> ProviderStatus {
        ProviderStatus::Disabled
    }
    async fn embed_query(&self, _text: &str) -> MemoryResult<Option<Vec<f32>>> {
        Ok(None)
    }
    async fn embed_passages(&self, texts: &[String]) -> MemoryResult<Vec<Option<Vec<f32>>>> {
        Ok(vec![None; texts.len()])
    }
}

pub(crate) struct DisabledReranker;

#[async_trait]
impl Reranker for DisabledReranker {
    fn model_id(&self) -> &'static str {
        "none"
    }
    fn status(&self) -> ProviderStatus {
        ProviderStatus::Disabled
    }
    async fn score_pairs(
        &self,
        _query: &str,
        _passages: &[&str],
    ) -> MemoryResult<Option<Vec<f32>>> {
        Ok(None)
    }
}
