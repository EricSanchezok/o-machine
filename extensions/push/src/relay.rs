// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Relay v1. Only the installation submits a platform address. An OMS can issue
//! a fixed, neutral notification to one proven target using a separate capability.

use crate::crypto::{Fingerprint, OpaqueId, Secret};
use serde::{Deserialize, Serialize};
use url::Url;

pub const CHALLENGE_PATH: &str = "/v1/challenge";
pub const CONFIRM_PATH: &str = "/v1/confirm";
pub const VERIFY_PATH: &str = "/v1/verify";
pub const SEND_PATH: &str = "/v1/send";
pub const REVOKE_PATH: &str = "/v1/revoke";
pub const CHALLENGE_LIFETIME_MS: i64 = 300_000;
pub const ROUTE_LIFETIME_MS: i64 = 30 * 86_400_000;
pub const MAX_SEND_LIFETIME_MS: i64 = 600_000;
pub const MAX_RESPONSE_BYTES: usize = 4096;

/// A deployment has a single fixed authority. Local development uses an adb
/// reverse tunnel or a loopback simulator, never a cleartext LAN exception.
pub fn parse_origin(input: &str) -> Option<String> {
    if input.len() > 512
        || input.contains(['\\', '@', '?', '#'])
        || input.bytes().any(|b| b <= 32 || b == 127)
    {
        return None;
    }
    let url = Url::parse(input).ok()?;
    if url.path() != "/"
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let origin = url.origin().ascii_serialization();
    if input != origin && input != format!("{origin}/") {
        return None;
    }
    match (url.scheme(), url.host()?) {
        ("https", _) => Some(origin),
        ("http", url::Host::Ipv4(ip)) if ip.is_loopback() => Some(origin),
        ("http", url::Host::Ipv6(ip)) if ip.is_loopback() => Some(origin),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Apns,
    Fcm,
    Huawei,
    Xiaomi,
    Honor,
    Oppo,
    Vivo,
    UnifiedPush,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    En,
    ZhHans,
}

impl Language {
    pub fn title(self) -> &'static str {
        "Roamie"
    }
    pub fn verification_body(self) -> &'static str {
        match self {
            Self::En => "Tap to finish turning on notifications",
            Self::ZhHans => "点按完成通知验证",
        }
    }

    pub fn body(self) -> &'static str {
        match self {
            Self::En => "New activity in Roamie",
            Self::ZhHans => "Roamie 有新动态",
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebPushKeys {
    pub p256dh: String,
    pub auth: String,
}

/// FCM HTTP v1 accepts two distinct target fields during migration. An address
/// without this extension retains the original registration token semantics.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FcmTarget {
    InstallationId,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Address {
    pub provider: Provider,
    pub application: String,
    pub token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fcm_target: Option<FcmTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_push: Option<WebPushKeys>,
}

/// The phone commits to two independent capabilities before delivery. Neither
/// verifier is an accepted credential. The challenge itself only travels by push.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChallengeRequest {
    pub registration: OpaqueId,
    pub administrator: Fingerprint,
    pub sender: Fingerprint,
    pub address: Address,
    pub language: Language,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfirmRequest {
    pub registration: OpaqueId,
    pub administrator: Secret,
    pub challenge: Secret,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grant {
    pub registration: OpaqueId,
    pub sender: Secret,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevokeRequest {
    pub registration: OpaqueId,
    pub administrator: Secret,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SendRequest {
    pub grant: Grant,
    pub delivery: OpaqueId,
    pub hint: String,
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Accepted,
    InvalidAddress,
    /// Provider explicitly declined the message. Retrying is safe after backoff.
    Retryable,
    /// The provider may have received this message. Never retry or fail over.
    Unknown,
    Unavailable,
    Denied,
    Rejected,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Response {
    pub outcome: Outcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
}

impl Response {
    pub const fn new(outcome: Outcome) -> Self {
        Self {
            outcome,
            expires_at_ms: None,
        }
    }
    pub const fn active(expires_at_ms: i64) -> Self {
        Self {
            outcome: Outcome::Accepted,
            expires_at_ms: Some(expires_at_ms),
        }
    }
}
