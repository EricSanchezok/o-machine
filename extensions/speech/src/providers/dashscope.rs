// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Beijing Model Studio. Protocol and catalogue identifiers:
//! <https://help.aliyun.com/zh/model-studio/qwen-asr-api-reference>
//! <https://help.aliyun.com/zh/model-studio/qwen-tts-api>
//! <https://help.aliyun.com/zh/model-studio/qwen-tts-voice-list>

pub(super) mod events;

use reqwest::{Client, RequestBuilder};
use serde_json::{Value, json};

use super::{Result, download::trusted_download, invalid_response, send, send_json};
use crate::{route::SynthesisPlan, wave};

pub(crate) const RECOGNITION_MODEL: &str = "qwen3-asr-flash";
pub(crate) const SYNTHESIS_MODEL: &str = "qwen3-tts-flash";

/// Suggestions for the stock model only. A deployment can replace the whole list.
pub(crate) fn voices() -> impl Iterator<Item = (&'static str, &'static str)> {
    include_str!("qwen-voices.tsv")
        .lines()
        .filter_map(|row| row.split_once('\t'))
}

pub(super) fn recognition(client: &Client, model: &str, encoded: &str) -> RequestBuilder {
    client
        .post("https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions")
        .json(&json!({
            "model": model,
            "messages": [{"role":"user","content":[{"type":"input_audio","input_audio":{
                "data":format!("data:audio/wav;base64,{encoded}")
            }}]}],
            "stream": false,
            "asr_options": {"enable_itn": false}
        }))
}

pub(super) fn synthesis(client: &Client, plan: &SynthesisPlan, text: &str) -> RequestBuilder {
    client
        .post(
            "https://dashscope.aliyuncs.com/api/v1/services/aigc/multimodal-generation/generation",
        )
        .json(&json!({
            "model": plan.model,
            "input": {"text": text, "voice": plan.voice, "language_type":"Auto"}
        }))
}

pub(super) async fn synthesize(
    client: &Client,
    plan: &SynthesisPlan,
    key: Option<&str>,
    text: &str,
) -> Result<Vec<u8>> {
    let response = send_json(
        synthesis(client, plan, text),
        key,
        wave::MAX_PLAYBACK_BYTES.div_ceil(3) * 4 + 16_384,
    )
    .await?;
    let audio = response
        .pointer("/output/audio")
        .ok_or_else(invalid_response)?;
    if let Some(data) = audio
        .get("data")
        .and_then(Value::as_str)
        .filter(|data| !data.is_empty())
    {
        return wave::decode(data, wave::MAX_PLAYBACK_BYTES).map_err(|_| invalid_response());
    }
    let url = audio
        .get("url")
        .and_then(Value::as_str)
        .and_then(trusted_download)
        .ok_or_else(invalid_response)?;
    // A result request never receives the bearer header used for synthesis.
    send(client.get(url), None, wave::MAX_PLAYBACK_BYTES).await
}
