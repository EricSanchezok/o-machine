// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use crate::relay::{MAX_RESPONSE_BYTES, Outcome, Response, parse_origin};
use reqwest::{Client, redirect::Policy};
use serde::Serialize;
use std::time::Duration;

#[derive(Clone)]
pub(crate) struct Transport {
    http: Client,
    loopback: Client,
}

impl Transport {
    pub(crate) fn new() -> Result<Self, reqwest::Error> {
        let client = || {
            Client::builder()
                .redirect(Policy::none())
                .retry(reqwest::retry::never())
                .connect_timeout(Duration::from_secs(4))
                .timeout(Duration::from_secs(12))
        };
        Ok(Self {
            http: client().build()?,
            loopback: client().no_proxy().build()?,
        })
    }

    // parse_origin permits cleartext only on numeric loopback. Keep those
    // requests local even if the host proxies every HTTP destination.
    fn client_for(&self, validated_origin: &str) -> &Client {
        if validated_origin.starts_with("http://") {
            &self.loopback
        } else {
            &self.http
        }
    }

    #[cfg(feature = "host")]
    pub(crate) async fn healthy(&self, origin: &str) -> bool {
        let Some(origin) = parse_origin(origin) else {
            return false;
        };
        self.client_for(&origin)
            .get(format!("{origin}/health"))
            .send()
            .await
            .is_ok_and(|result| {
                result.status() == 200
                    && result
                        .headers()
                        .get("roamie-relay")
                        .is_some_and(|value| value == "1")
            })
    }

    pub(crate) async fn post(
        &self,
        origin: &str,
        path: &str,
        request: &impl Serialize,
    ) -> Response {
        let Some(origin) = parse_origin(origin) else {
            return Response::new(Outcome::Denied);
        };
        let response = self
            .client_for(&origin)
            .post(format!("{origin}{path}"))
            .json(request)
            .send()
            .await;
        let mut response = match response {
            Ok(response) => response,
            Err(error) if error.is_connect() => return Response::new(Outcome::Retryable),
            Err(_) => return Response::new(Outcome::Unknown),
        };
        match response.status().as_u16() {
            200 => {}
            400 | 413 | 422 => return Response::new(Outcome::Rejected),
            401 | 403 | 404 => return Response::new(Outcome::Denied),
            429 => return Response::new(Outcome::Retryable),
            _ => return Response::new(Outcome::Unknown),
        }
        let mut bytes = Vec::new();
        loop {
            match response.chunk().await {
                Ok(None) => break,
                Ok(Some(chunk))
                    if bytes.len().saturating_add(chunk.len()) <= MAX_RESPONSE_BYTES =>
                {
                    bytes.extend_from_slice(&chunk);
                }
                _ => return Response::new(Outcome::Unknown),
            }
        }
        serde_json::from_slice(&bytes).unwrap_or_else(|_| Response::new(Outcome::Unknown))
    }
}
