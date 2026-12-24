// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A watch advertises one installation and waits for at most one request.
//! The installation key and request nonce travel only over authenticated Control.

use serde::{Deserialize, Serialize};

pub const INTERFACE: &str = "location@1.0";
pub const PACKAGE: &str = "omachine/location";
pub const WATCH: &str = "watch";
pub const RESOLVE: &str = "resolve";
pub const FIX_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);
pub const ACTIONS: &[&str] = &[WATCH, RESOLVE];

#[must_use]
pub fn valid_id(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    Android,
    Ios,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    Undetermined,
    Denied,
    Approximate,
    Precise,
}

impl Permission {
    #[must_use]
    pub const fn can_sample(self) -> bool {
        matches!(self, Self::Approximate | Self::Precise)
    }
}

/// A native observation. WGS 84 degrees, horizontal accuracy in metres and
/// the sensor's acquisition time, independent of transmission time.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fix {
    pub latitude: f64,
    pub longitude: f64,
    pub accuracy_m: f64,
    pub observed_at_ms: i64,
}

impl Fix {
    #[must_use]
    pub fn valid(&self) -> bool {
        (-90.0..=90.0).contains(&self.latitude)
            && (-180.0..=180.0).contains(&self.longitude)
            && (0.0..=20_100_000.0).contains(&self.accuracy_m)
            && self.observed_at_ms > 0
    }

    /// Discard sub-grid precision on the phone. The farthest corner of a
    /// 0.01 degree cell is under 800 m away, including at the equator.
    #[must_use]
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub fn coarse(self) -> Option<CoarseFix> {
        self.valid().then(|| CoarseFix {
            latitude_e2: (self.latitude * 100.0).round() as i16,
            longitude_e2: (self.longitude * 100.0).round() as i16,
            accuracy_km: ((self.accuracy_m + 800.0) / 1000.0).ceil() as u16,
            observed_at_ms: self.observed_at_ms,
        })
    }
}

/// The routine reporting type cannot represent exact coordinates.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoarseFix {
    pub latitude_e2: i16,
    pub longitude_e2: i16,
    pub accuracy_km: u16,
    pub observed_at_ms: i64,
}

impl CoarseFix {
    #[must_use]
    pub fn valid(&self) -> bool {
        (-9000..=9000).contains(&self.latitude_e2)
            && (-18000..=18000).contains(&self.longitude_e2)
            && (1..=20_101).contains(&self.accuracy_km)
            && self.observed_at_ms > 0
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Watch {
    pub installation: String,
    pub platform: Platform,
    pub permission: Permission,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coarse: Option<CoarseFix>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assignment {
    pub request: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resolution {
    pub installation: String,
    pub request: String,
    pub outcome: Outcome,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "fix",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Outcome {
    Precise(Fix),
    Approximate(CoarseFix),
    Denied,
    Unavailable,
}
