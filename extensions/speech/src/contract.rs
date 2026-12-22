// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use serde::{Deserialize, Serialize};

pub const INTERFACE: &str = "speech@1.0";
pub const STATUS: &str = "status";
pub const RECOGNIZE: &str = "recognize";
pub const SYNTHESIZE: &str = "synthesize";
pub const PREVIEW: &str = "preview";
pub const ACTIONS: [&str; 4] = [STATUS, RECOGNIZE, SYNTHESIZE, PREVIEW];
pub const MAX_TEXT_CHARACTERS: usize = 120;
pub const MAX_READING_PARTS: usize = 32;
pub const MAX_TRANSCRIPT_BYTES: usize = 8192;

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct SpeechStatus {
    pub configured: bool,
    pub revision: u64,
    pub voice: String,
    pub voices: Vec<String>,
    pub provider: String,
    pub recognition_model: String,
    pub synthesis_model: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RecognitionRequest {
    pub wave_base64: String,
}

#[derive(Serialize, Deserialize)]
pub struct Transcript {
    pub text: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SynthesisRequest {
    pub text: String,
    /// Pins all chunks of a long reading to one configuration.
    pub revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reading: Option<ReadingPart>,
}

/// An unpredictable, client-generated, per-reading identifier. Indices start at zero.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadingPart {
    pub id: String,
    pub index: usize,
    pub count: usize,
}

#[derive(Serialize, Deserialize, Clone, Copy)]
#[serde(rename_all = "kebab-case")]
pub enum PreviewLanguage {
    En,
    #[serde(rename = "zh-Hans")]
    SimplifiedChinese,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PreviewRequest {
    pub voice: String,
    pub language: PreviewLanguage,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct SynthesizedAudio {
    pub wave_base64: String,
    pub revision: u64,
    pub voice: String,
}

pub(crate) fn valid_utterance(text: &str) -> bool {
    !text.trim().is_empty()
        && text.chars().count() <= MAX_TEXT_CHARACTERS
        && !text.chars().any(|c| c.is_control() && !c.is_whitespace())
}
