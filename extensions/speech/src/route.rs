// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Only non-secret settings may outlive the current Control request.

use reqwest::Url;

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Destination {
    DashScope,
    OpenAiCompatible(Url),
}

#[derive(Clone)]
pub(crate) struct SynthesisPlan {
    pub destination: Destination,
    pub model: String,
    pub voice: String,
    pub speed: Option<f64>,
}
