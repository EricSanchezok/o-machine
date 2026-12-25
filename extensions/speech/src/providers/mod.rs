// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Transport policy shared by the supported audio protocols.

pub(super) mod compatible;
pub(super) mod dashscope;
mod download;
mod playback;
pub(crate) use playback::SynthesisStream;

use std::time::Duration;

use reqwest::{Client, RequestBuilder, Response, redirect::Policy};
use sdk::ExtensionHandlerError;
use serde_json::Value;

use crate::{
    MAX_TRANSCRIPT_BYTES,
    route::{Destination, SynthesisPlan},
    wave,
};

pub(crate) const PROVIDER_TIMEOUT: Duration = Duration::from_secs(28);

type Result<T> = std::result::Result<T, ExtensionHandlerError>;

pub(crate) struct Connection<'a> {
    pub destination: Destination,
    pub key: Option<&'a str>,
}

pub(crate) struct Providers {
    remote: Client,
    local: Client,
}

impl Providers {
    pub(crate) fn new() -> Result<Self> {
        let client = || {
            Client::builder()
                .redirect(Policy::none())
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(20))
        };
        Ok(Self {
            remote: client()
                .https_only(true)
                .build()
                .map_err(|_| unavailable())?,
            // Numeric loopback is local to OMS. Do not pass microphone data to a proxy.
            local: client().no_proxy().build().map_err(|_| unavailable())?,
        })
    }

    fn client(&self, destination: &Destination) -> &Client {
        match destination {
            Destination::OpenAiCompatible(url) if compatible::is_loopback(url) => &self.local,
            _ => &self.remote,
        }
    }

    pub(crate) async fn recognize(
        &self,
        connection: &Connection<'_>,
        model: &str,
        encoded: &str,
        wave: Vec<u8>,
    ) -> Result<String> {
        let client = self.client(&connection.destination);
        let (request, path) = match &connection.destination {
            Destination::DashScope => (
                dashscope::recognition(client, model, encoded),
                "/choices/0/message/content",
            ),
            Destination::OpenAiCompatible(base) => {
                (compatible::recognition(client, base, model, wave)?, "/text")
            }
        };
        let response = send_json(request, connection.key, 64 * 1024).await?;
        let text = response
            .pointer(path)
            .and_then(Value::as_str)
            .ok_or_else(invalid_response)?
            .trim();
        if text.is_empty() {
            return Err(ExtensionHandlerError::new(
                "no_speech",
                "No speech was recognized",
            ));
        }
        if text.len() > MAX_TRANSCRIPT_BYTES {
            return Err(invalid_response());
        }
        Ok(text.to_owned())
    }

    pub(crate) async fn synthesize(
        &self,
        plan: &SynthesisPlan,
        key: Option<&str>,
        text: &str,
    ) -> Result<Vec<u8>> {
        let client = self.client(&plan.destination);
        let audio = match &plan.destination {
            Destination::DashScope => dashscope::synthesize(client, plan, key, text).await?,
            Destination::OpenAiCompatible(base) => {
                let request = compatible::synthesis(client, base, plan, text)?;
                send(request, key, wave::MAX_PLAYBACK_BYTES).await?
            }
        };
        wave::normalize_download(&audio).map_err(|_| invalid_response())
    }
}

async fn send_json(request: RequestBuilder, key: Option<&str>, limit: usize) -> Result<Value> {
    let bytes = send(request, key, limit).await?;
    serde_json::from_slice(&bytes).map_err(|_| invalid_response())
}

async fn send(request: RequestBuilder, key: Option<&str>, limit: usize) -> Result<Vec<u8>> {
    let response = open(request, key, limit).await?;
    bounded_body(response, limit).await
}

async fn open(request: RequestBuilder, key: Option<&str>, limit: usize) -> Result<Response> {
    let request = match key {
        Some(token) => request.bearer_auth(token),
        None => request,
    };
    let response = request.send().await.map_err(|_| unavailable())?;
    match response.status().as_u16() {
        200 => {}
        401 | 403 => {
            return Err(ExtensionHandlerError::new(
                "provider_access",
                "Check the Speech credential and model access",
            ));
        }
        429 => {
            return Err(ExtensionHandlerError::new(
                "provider_limited",
                "Speech quota or request limit reached",
            ));
        }
        _ => return Err(unavailable()),
    }
    if response
        .content_length()
        .is_some_and(|size| size > limit as u64)
    {
        return Err(invalid_response());
    }
    Ok(response)
}

async fn bounded_body(mut response: Response, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
        if chunk.len() > limit - bytes.len() {
            return Err(invalid_response());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn invalid_response() -> ExtensionHandlerError {
    ExtensionHandlerError::new(
        "invalid_speech_response",
        "Speech provider returned an invalid result",
    )
}

fn unavailable() -> ExtensionHandlerError {
    ExtensionHandlerError::unavailable("Speech provider is unavailable")
}
