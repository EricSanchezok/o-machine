// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Alibaba Cloud Model Studio, Beijing. Request/response formats and voice catalogue:
//! <https://help.aliyun.com/zh/model-studio/qwen-asr-api-reference>
//! <https://help.aliyun.com/zh/model-studio/qwen-tts-api>
//! <https://help.aliyun.com/zh/model-studio/qwen-tts-voice-list>

use std::time::Duration;

use reqwest::{Client, Response, Url, redirect::Policy};
use sdk::ExtensionHandlerError;
use serde_json::{Value, json};

use crate::{MAX_TRANSCRIPT_BYTES, wave};

const RECOGNITION_ENDPOINT: &str =
    "https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions";
const SYNTHESIS_ENDPOINT: &str =
    "https://dashscope.aliyuncs.com/api/v1/services/aigc/multimodal-generation/generation";
const RESULT_HOST: &str = "dashscope-result-bj.oss-cn-beijing.aliyuncs.com";
pub(super) const RECOGNITION_MODEL: &str = "qwen3-asr-flash";
pub(super) const SYNTHESIS_MODEL: &str = "qwen3-tts-flash";
pub(super) const VOICES: [&str; 6] = ["Cherry", "Ethan", "Serena", "Chelsie", "Momo", "Vivian"];

type Result<T> = std::result::Result<T, ExtensionHandlerError>;

pub(super) struct DashScope {
    http: Client,
}

impl DashScope {
    pub(super) fn new() -> Result<Self> {
        let http = Client::builder()
            .https_only(true)
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|_| unavailable())?;
        Ok(Self { http })
    }

    pub(super) async fn recognize(&self, key: &str, wave_base64: &str) -> Result<String> {
        let response = self
            .post(
                key,
                RECOGNITION_ENDPOINT,
                &json!({
                    "model": RECOGNITION_MODEL,
                    "messages": [{"role":"user","content":[{"type":"input_audio","input_audio":{
                        "data":format!("data:audio/wav;base64,{wave_base64}")
                    }}]}],
                    "stream": false,
                    "asr_options": {"enable_itn": false}
                }),
                64 * 1024,
            )
            .await?;
        let text = response
            .pointer("/choices/0/message/content")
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

    pub(super) async fn synthesize(&self, key: &str, voice: &str, text: &str) -> Result<Vec<u8>> {
        let response = self
            .post(
                key,
                SYNTHESIS_ENDPOINT,
                &json!({
                    "model": SYNTHESIS_MODEL,
                    "input": {"text":text, "voice":voice, "language_type":"Auto"}
                }),
                wave::MAX_PLAYBACK_BYTES.div_ceil(3) * 4 + 16_384,
            )
            .await?;
        let audio = response
            .pointer("/output/audio")
            .ok_or_else(invalid_response)?;
        let bytes = if let Some(data) = audio
            .get("data")
            .and_then(Value::as_str)
            .filter(|data| !data.is_empty())
        {
            wave::decode(data, wave::MAX_PLAYBACK_BYTES).map_err(|_| invalid_response())?
        } else {
            let location = audio
                .get("url")
                .and_then(Value::as_str)
                .ok_or_else(invalid_response)?;
            let url = trusted_download(location)?;
            // Never forward the service key, cookies, or redirects to result storage.
            let result = self.http.get(url).send().await.map_err(|_| unavailable())?;
            bounded_body(result, wave::MAX_PLAYBACK_BYTES).await?
        };
        wave::normalize_download(&bytes).map_err(|_| invalid_response())
    }

    async fn post(&self, key: &str, endpoint: &str, body: &Value, limit: usize) -> Result<Value> {
        let response = self
            .http
            .post(endpoint)
            .bearer_auth(key)
            .json(body)
            .send()
            .await
            .map_err(|_| unavailable())?;
        let bytes = bounded_body(response, limit).await?;
        serde_json::from_slice(&bytes).map_err(|_| invalid_response())
    }
}

pub(super) fn trusted_download(location: &str) -> Result<Url> {
    let mut url = Url::parse(location).map_err(|_| invalid_response())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str() != Some(RESULT_HOST)
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || !std::path::Path::new(url.path())
            .extension()
            .is_some_and(|suffix| suffix.eq_ignore_ascii_case("wav"))
    {
        return Err(invalid_response());
    }
    url.set_scheme("https").map_err(|()| invalid_response())?;
    Ok(url)
}

async fn bounded_body(mut response: Response, limit: usize) -> Result<Vec<u8>> {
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
