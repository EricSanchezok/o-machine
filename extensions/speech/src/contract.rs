// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub const INTERFACE: &str = "speech@1.1";
pub const STATUS: &str = "status";
pub const RECOGNIZE: &str = "recognize";
/// Optional. Reject a part before contacting a provider if the loaded settings changed.
pub const RECOGNIZE_PART: &str = "recognize_part";
pub const SYNTHESIZE: &str = "synthesize";
/// Optional. Discover this action independently of the required 1.1 actions.
pub const SYNTHESIZE_NEXT: &str = "synthesize_next";
pub const MAX_BLOCKS_PER_PART: usize = 32;
pub const PREVIEW: &str = "preview";
pub const ACTIONS: [&str; 4] = [STATUS, RECOGNIZE, SYNTHESIZE, PREVIEW];
pub const MAX_TEXT_CHARACTERS: usize = 120;
pub const MAX_READING_PARTS: usize = 32;
pub const MAX_TRANSCRIPT_BYTES: usize = 8192;
pub(crate) const MAX_MODEL_BYTES: usize = 128;
pub const MAX_VOICE_BYTES: usize = 128;
pub const MAX_VOICE_CHOICES: usize = 64;
pub const MIN_SYNTHESIS_SPEED: f64 = 0.25;
pub const MAX_SYNTHESIS_SPEED: f64 = 4.0;

/// Local configuration only. No provider request is made to inspect status.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SpeechState {
    Configured,
    Disabled,
    MissingCredential,
    InvalidConfiguration,
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub struct SpeechStatus {
    /// True when both operations are configured for a conversation.
    pub configured: bool,
    pub revision: u64,
    pub voice: String,
    pub voices: Vec<String>,
    pub provider: String,
    pub recognition_model: String,
    pub synthesis_model: String,
    pub recognition_provider: String,
    pub synthesis_provider: String,
    pub recognition_state: SpeechState,
    pub synthesis_state: SpeechState,
    /// Absent when the selected protocol cannot control speaking speed.
    pub synthesis_speed: Option<f64>,
    /// Locale → voice ID → display name. IDs are opaque and remain the wire values.
    #[serde(default)]
    pub voice_labels: BTreeMap<String, BTreeMap<String, String>>,
}

/// Limits apply to third-party implementations as well as the bundled service.
/// An operator may select a voice outside the list of suggested voices.
#[cfg(feature = "client")]
impl SpeechStatus {
    pub(crate) fn is_valid(&self) -> bool {
        let both_configured = self.recognition_state == SpeechState::Configured
            && self.synthesis_state == SpeechState::Configured;
        if self.configured != both_configured || self.voices.len() > MAX_VOICE_CHOICES + 1 {
            return false;
        }
        let valid_model = |model: &str, state| {
            (state != SpeechState::Configured && model.is_empty())
                || valid_id(model, MAX_MODEL_BYTES)
        };
        let choices: std::collections::BTreeSet<_> = self.voices.iter().collect();
        choices.len() == self.voices.len()
            && self.voices.iter().all(|id| valid_id(id, MAX_VOICE_BYTES))
            && (choices.contains(&self.voice)
                || (self.synthesis_state != SpeechState::Configured && self.voice.is_empty()))
            && self.synthesis_speed.is_none_or(valid_synthesis_speed)
            && valid_model(&self.recognition_model, self.recognition_state)
            && valid_model(&self.synthesis_model, self.synthesis_state)
            && [
                &self.recognition_provider,
                &self.synthesis_provider,
                &self.provider,
            ]
            .into_iter()
            .all(|name| name.is_empty() || valid_id(name, 128))
            && self.voice_labels.len() <= 16
            && self.voice_labels.iter().all(|(locale, labels)| {
                valid_id(locale, 32)
                    && labels
                        .iter()
                        .all(|(id, name)| choices.contains(id) && valid_id(name, MAX_VOICE_BYTES))
            })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RecognitionRequest {
    pub wave_base64: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RecognitionPart {
    pub wave_base64: String,
    pub revision: u64,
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
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ReadingPart {
    pub id: String,
    pub index: usize,
    pub count: usize,
}

impl ReadingPart {
    pub fn is_valid(&self) -> bool {
        self.id.len() == 32
            && self.id.bytes().all(|c| c.is_ascii_hexdigit())
            && (1..=MAX_READING_PARTS).contains(&self.count)
            && self.index < self.count
    }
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synthesis_speed: Option<f64>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct SynthesizedAudio {
    pub wave_base64: String,
    pub revision: u64,
    pub voice: String,
}

/// Only block zero carries text. The first block of the first part may
/// select the currently loaded revision. All subsequent requests must pin it.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NextBlockRequest {
    pub reading: ReadingPart,
    pub block: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct AudioBlock {
    #[serde(flatten)]
    pub audio: SynthesizedAudio,
    pub more: bool,
}

pub fn valid_synthesis_speed(speed: f64) -> bool {
    (MIN_SYNTHESIS_SPEED..=MAX_SYNTHESIS_SPEED).contains(&speed)
}

pub(crate) fn valid_id(id: &str, limit: usize) -> bool {
    !id.is_empty()
        && id.len() <= limit
        && id.trim() == id
        && !id.chars().any(char::is_control)
        && !id.contains("://")
}

pub(crate) fn valid_utterance(text: &str) -> bool {
    !text.trim().is_empty()
        && text.chars().count() <= MAX_TEXT_CHARACTERS
        && !text.chars().any(|c| c.is_control() && !c.is_whitespace())
}
