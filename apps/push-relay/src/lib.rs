// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Deployable mobile notification relay. No pairing token, OMS login or
//! conversation data is accepted by this service.

pub mod config;
pub mod env;
mod http;
pub mod provider;
mod storage;

use async_trait::async_trait;
use om_ext_push::{
    crypto::OpaqueId,
    relay::{Address, Language, Outcome},
};
use std::time::{SystemTime, UNIX_EPOCH};

pub use http::router;
pub use storage::{Store, StoreError};

pub struct Alert {
    pub hint: String,
    pub language: Language,
    pub delivery: OpaqueId,
    pub expires_at_ms: i64,
}

#[async_trait]
pub trait Sender: Send + Sync + 'static {
    fn validate(&self, address: &Address) -> Result<(), Outcome>;
    async fn send(&self, address: &Address, alert: &Alert) -> Outcome;
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
        .unwrap_or_default()
}
