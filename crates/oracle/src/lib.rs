// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Multi-vendor streaming LLM router, `models.dev` v2 catalog, multimodal `Part::Blob`
//! materialization, and pre-first-delta failover implementing [`kernel::oracle::Oracle`].

pub mod catalog;
pub mod config;
pub mod error;
pub mod media;
pub mod probe;
mod protocol;
pub mod retry;
pub mod router;
pub mod sse;

pub use catalog::{
    CatalogFetchOutcome, CatalogModel, CatalogProvider, MODELS_DEV_API_URL, ModelCatalog,
    discover_providers_from_env, discover_providers_from_process_env,
};
pub use config::{
    DEFAULT_CONNECT_TIMEOUT, DEFAULT_MAX_INLINE_BLOB_BYTES, DEFAULT_REQUEST_TIMEOUT, ModelOverride,
    ModelPricing, OracleConfig, ProviderConfig, RetryPolicy, RouteConfig, RouteTarget,
    WireProtocol,
};
pub use probe::{DEFAULT_PROBE_TIMEOUT, ProbeReport};
pub use router::OracleRouter;
