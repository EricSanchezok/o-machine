// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One account per provider and signed application. All payloads are generated
//! here after validating a single platform target.

mod access;
mod account;
mod auth;
pub mod message;
mod request;
mod response;
mod unified;

use crate::{
    Alert, Sender,
    config::{ConfigurationError, Deployment, valid_application},
    now_ms,
};
use async_trait::async_trait;
use om_ext_push::{
    crypto::Hint,
    relay::{Address, Outcome, Provider},
};
use reqwest::{Client, redirect::Policy};
use serde_json::Value;
use std::{collections::HashMap, time::Duration};

use access::AccessCache;
use account::Account;
pub use response::classify;

pub struct Platforms {
    client: Client,
    loopback: Client,
    application: String,
    routes: HashMap<Provider, Route>,
}

struct Route {
    account: Account,
    credentials: AccessCache,
}

impl Platforms {
    pub fn load(deployment: &Deployment) -> Result<Self, ConfigurationError> {
        if !valid_application(&deployment.application) || deployment.routes.is_empty() {
            return Err(ConfigurationError::Invalid);
        }
        let mut routes = HashMap::new();
        for route in &deployment.routes {
            let account =
                Account::load(route).ok_or(ConfigurationError::Provider(route.provider))?;
            let value = Route {
                account,
                credentials: AccessCache::default(),
            };
            if routes.insert(route.provider, value).is_some() {
                return Err(ConfigurationError::Provider(route.provider));
            }
        }
        let client = || {
            Client::builder()
                .redirect(Policy::none())
                .retry(reqwest::retry::never())
                .connect_timeout(Duration::from_secs(3))
                .timeout(Duration::from_secs(5))
        };
        Ok(Self {
            client: client().build().map_err(|_| ConfigurationError::Invalid)?,
            loopback: client()
                .no_proxy()
                .build()
                .map_err(|_| ConfigurationError::Invalid)?,
            routes,
            application: deployment.application.clone(),
        })
    }
}

#[async_trait]
impl Sender for Platforms {
    fn validate(&self, address: &Address) -> Result<(), Outcome> {
        if address.application != self.application {
            return Err(Outcome::Denied);
        }
        let route = self
            .routes
            .get(&address.provider)
            .ok_or(Outcome::Unavailable)?;
        if address.token.is_empty()
            || address.token.len() > 4096
            || (address.fcm_target.is_some() && address.provider != Provider::Fcm)
        {
            return Err(Outcome::InvalidAddress);
        }
        if let Account::UnifiedPush { origins, .. } = &route.account {
            return unified::subscription(address, origins).map(|_| ());
        }
        if address.web_push.is_some()
            || address
                .token
                .bytes()
                .any(|c| !c.is_ascii_graphic() || matches!(c, b',' | b';' | b'"' | b'\\'))
        {
            return Err(Outcome::InvalidAddress);
        }
        if address.provider == Provider::Apns
            && (!address.token.len().is_multiple_of(2)
                || !address
                    .token
                    .bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')))
        {
            return Err(Outcome::InvalidAddress);
        }
        Ok(())
    }

    async fn send(&self, address: &Address, alert: &Alert) -> Outcome {
        if let Err(outcome) = self.validate(address) {
            return outcome;
        }
        if Hint::parse(&alert.hint).is_err() {
            return Outcome::Rejected;
        }
        let Some(route) = self.routes.get(&address.provider) else {
            return Outcome::Unavailable;
        };
        route
            .credentials
            .send(
                address.provider,
                || auth::authorize(&self.client, &route.account),
                |access| async move {
                    self.submit(&route.account, &access.value, address, alert)
                        .await
                },
            )
            .await
    }
}

impl Platforms {
    async fn submit(
        &self,
        account: &Account,
        token: &str,
        address: &Address,
        alert: &Alert,
    ) -> Result<(u16, Value), Outcome> {
        let request = request::build(&self.client, account, token, address, alert)?;
        // Keep allowlisted HTTP loopback subscriptions off system proxies.
        let transport =
            if address.provider == Provider::UnifiedPush && request.url().scheme() == "http" {
                &self.loopback
            } else {
                &self.client
            };
        let response = transport.execute(request).await.map_err(|error| {
            if error.is_connect() {
                Outcome::Retryable
            } else {
                Outcome::Unknown
            }
        })?;
        let status = response.status().as_u16();
        let body = read_response(response).await.unwrap_or(Value::Null);
        Ok((status, body))
    }
}

async fn read_response(mut response: reqwest::Response) -> Option<Value> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len().saturating_add(chunk.len()) > 65536 {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).ok()
}
