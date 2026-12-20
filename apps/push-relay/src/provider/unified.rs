// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! RFC 8030, 8291 and 8292 via web-push-native. A distributor URI is accepted
//! only for an exact origin preconfigured by the relay operator.

use super::account::Vapid;
use crate::Alert;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use om_ext_push::relay::{Address, Outcome};
use reqwest::Request;
use std::time::Duration;
use url::Url;
use web_push_native::{Auth, WebPushBuilder, p256::PublicKey};

pub(super) fn subscription(
    address: &Address,
    origins: &[String],
) -> Result<WebPushBuilder, Outcome> {
    let token = &address.token;
    let url = Url::parse(token).map_err(|_| Outcome::InvalidAddress)?;
    if url.as_str() != token
        || url.username() != ""
        || url.password().is_some()
        || url.fragment().is_some()
        || url.path() == "/"
        || !origins.contains(&url.origin().ascii_serialization())
    {
        return Err(Outcome::Denied);
    }
    let keys = address.web_push.as_ref().ok_or(Outcome::InvalidAddress)?;
    let key = URL_SAFE_NO_PAD
        .decode(&keys.p256dh)
        .map_err(|_| Outcome::InvalidAddress)?;
    let auth: Auth = URL_SAFE_NO_PAD
        .decode(&keys.auth)
        .ok()
        .and_then(|a| a.try_into().ok())
        .ok_or(Outcome::InvalidAddress)?;
    if key.len() != 65 || key[0] != 4 {
        return Err(Outcome::InvalidAddress);
    }
    let public = PublicKey::from_sec1_bytes(&key).map_err(|_| Outcome::InvalidAddress)?;
    Ok(WebPushBuilder::new(
        token.parse().map_err(|_| Outcome::InvalidAddress)?,
        public,
        auth,
    ))
}

pub(super) fn request(
    address: &Address,
    origins: &[String],
    vapid: Option<&Vapid>,
    alert: &Alert,
    ttl: u64,
) -> Result<Request, Outcome> {
    let builder = subscription(address, origins)?.with_valid_duration(Duration::from_secs(ttl));
    let payload = alert.hint.as_bytes();
    let request = if let Some(config) = vapid {
        builder
            .with_vapid(&config.key, &config.contact)
            .build(payload)
    } else {
        builder.build(payload)
    }
    .map_err(|_| Outcome::Rejected)?;
    Request::try_from(request).map_err(|_| Outcome::Rejected)
}
