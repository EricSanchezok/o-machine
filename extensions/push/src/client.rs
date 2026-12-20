// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Only the installation enrolls its platform address. All routine preferences and
//! receipt lookups use the exact push@1.0 instance on the paired OMS.

use crate::{
    contract::{
        self, Destination, Presence, Proof, Register, Registration, Resolve, Status, Update,
    },
    provider::relay::Transport,
    relay::{self, ChallengeRequest, ConfirmRequest, Response, RevokeRequest},
};
use sdk::{GatewayError, OMachineClient};
use serde::{Serialize, de::DeserializeOwned};

pub struct PushClient<'a> {
    client: &'a OMachineClient,
    namespace: &'a str,
}

impl<'a> PushClient<'a> {
    pub fn new(client: &'a OMachineClient, namespace: &'a str) -> sdk::Result<Self> {
        if !proto::permissions::is_valid_control_namespace(namespace) {
            return Err(GatewayError::Codec("Invalid push namespace".into()));
        }
        Ok(Self { client, namespace })
    }

    pub async fn status(&self) -> sdk::Result<Status> {
        self.call(contract::STATUS, &serde_json::json!({})).await
    }

    pub async fn register(&self, request: &Register) -> sdk::Result<Registration> {
        self.call(contract::REGISTER, request).await
    }

    pub async fn update(&self, request: &Update) -> sdk::Result<Registration> {
        self.call(contract::UPDATE, request).await
    }

    pub async fn presence(&self, request: &Presence) -> sdk::Result<Registration> {
        self.call(contract::PRESENCE, request).await
    }

    pub async fn resolve(&self, request: &Resolve) -> sdk::Result<Destination> {
        self.call(contract::RESOLVE, request).await
    }

    pub async fn remove(&self, proof: &Proof) -> sdk::Result<Registration> {
        self.call(contract::REMOVE, proof).await
    }

    async fn call<T: DeserializeOwned>(
        &self,
        action: &str,
        request: &impl Serialize,
    ) -> sdk::Result<T> {
        let operation = format!("{}.{action}", self.namespace);
        let payload = serde_json::to_value(request)
            .map_err(|_| GatewayError::Codec("Invalid push request".into()))?;
        // A service can deny a single receipt on a valid connection. Preserve
        // the distinction from a gateway HTTP 401, which retires the pairing.
        let response = self.client.control(&operation, payload).await?;
        if !response.ok {
            return Err(GatewayError::Control {
                op: operation,
                code: response.payload["code"]
                    .as_str()
                    .unwrap_or("control_error")
                    .to_owned(),
                message: "The push service refused this request".into(),
                retryable: response.payload["retryable"].as_bool().unwrap_or(false),
            });
        }
        serde_json::from_value(response.payload)
            .map_err(|_| GatewayError::Codec("Invalid push response".into()))
    }
}

pub struct EnrollmentClient {
    origin: String,
    transport: Transport,
}

impl EnrollmentClient {
    pub fn new(origin: &str) -> sdk::Result<Self> {
        let origin = relay::parse_origin(origin)
            .ok_or_else(|| GatewayError::Codec("Invalid relay origin".into()))?;
        let transport = Transport::new()
            .map_err(|_| GatewayError::Codec("Cannot configure enrollment client".into()))?;
        Ok(Self { origin, transport })
    }

    pub async fn challenge(&self, request: &ChallengeRequest) -> Response {
        self.transport
            .post(&self.origin, relay::CHALLENGE_PATH, request)
            .await
    }

    pub async fn confirm(&self, request: &ConfirmRequest) -> Response {
        self.transport
            .post(&self.origin, relay::CONFIRM_PATH, request)
            .await
    }

    pub async fn revoke(&self, request: &RevokeRequest) -> Response {
        self.transport
            .post(&self.origin, relay::REVOKE_PATH, request)
            .await
    }
}
