// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! OpenAI-compatible HTTP audio APIs. Model IDs belong to the configured server.
//! <https://developers.openai.com/api/reference/resources/audio/subresources/transcriptions/methods/create/>
//! <https://developers.openai.com/api/reference/resources/audio/subresources/speech/methods/create/>

use reqwest::{
    Client, RequestBuilder, Url,
    multipart::{Form, Part},
};
use serde_json::json;

use super::{Result, send, unavailable};
use crate::{route::SynthesisPlan, wave};

pub(crate) fn base_url(input: &str) -> Option<Url> {
    let (scheme, rest) = input.split_once("://")?;
    if !matches!(scheme, "https" | "http")
        || rest.is_empty()
        || rest.starts_with('/')
        || input.len() > 512
        || input.contains(['\\', '?', '#', '@'])
        || input.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let url = Url::parse(&format!("{}/", input.trim_end_matches('/'))).ok()?;
    if url.host().is_none()
        || url.port() == Some(0)
        || !url.username().is_empty()
        || url.password().is_some()
        || !(url.scheme() == "https" || (url.scheme() == "http" && is_loopback(&url)))
    {
        return None;
    }
    Some(url)
}

pub(super) fn is_loopback(url: &Url) -> bool {
    url.host_str().is_some_and(|host| {
        host.trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
    })
}

pub(super) fn recognition(
    client: &Client,
    base: &Url,
    model: &str,
    wave: Vec<u8>,
) -> Result<RequestBuilder> {
    let file = Part::bytes(wave)
        .file_name("utterance.wav")
        .mime_str("audio/wav")
        .map_err(|_| unavailable())?;
    let form = Form::new()
        .text("model", model.to_owned())
        .part("file", file);
    Ok(client
        .post(
            base.join("audio/transcriptions")
                .map_err(|_| unavailable())?,
        )
        .multipart(form))
}

pub(super) async fn synthesize(
    client: &Client,
    base: &Url,
    plan: &SynthesisPlan,
    key: Option<&str>,
    text: &str,
) -> Result<Vec<u8>> {
    let mut body = json!({
        "model": plan.model,
        "voice": plan.voice,
        "input": text,
        "response_format": "wav"
    });
    if let Some(speed) = plan.speed
        && (speed - 1.0).abs() > f64::EPSILON
    {
        body["speed"] = json!(speed);
    }
    let request = client
        .post(base.join("audio/speech").map_err(|_| unavailable())?)
        .json(&body);
    send(request, key, wave::MAX_PLAYBACK_BYTES).await
}
