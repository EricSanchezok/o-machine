// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translate one target's response. A 2xx response may still carry a rejection.
//! An ambiguous transmission or partial result cannot trigger failover.

use om_ext_push::relay::{Outcome, Provider};
use serde_json::Value;

pub fn classify(provider: Provider, http_status: u16, body: &Value) -> Outcome {
    if http_status == 429 {
        return Outcome::Retryable;
    }
    if http_status >= 500 {
        return Outcome::Unknown;
    }
    if provider == Provider::Apns
        && (http_status == 410
            || matches!(
                body["reason"].as_str(),
                Some("BadDeviceToken" | "Unregistered")
            ))
    {
        return Outcome::InvalidAddress;
    }
    if provider == Provider::Fcm
        && body
            .pointer("/error/details")
            .and_then(Value::as_array)
            .is_some_and(|details| {
                details
                    .iter()
                    .any(|item| item["errorCode"] == "UNREGISTERED")
            })
    {
        return Outcome::InvalidAddress;
    }
    if provider == Provider::UnifiedPush && matches!(http_status, 404 | 410) {
        return Outcome::InvalidAddress;
    }
    if matches!(http_status, 401 | 403) {
        return Outcome::Unavailable;
    }
    let code = number(&body["code"]).or_else(|| body.pointer("/error/code").and_then(number));
    if matches!(provider, Provider::Huawei | Provider::Honor) && code == Some(80_300_007) {
        return Outcome::InvalidAddress;
    }
    // Some services return a successful HTTP envelope for a rejected token.
    // OPPO and vivo assign different meanings to the same numeric value.
    let denied = match provider {
        Provider::Huawei | Provider::Honor => matches!(code, Some(80_200_001 | 80_200_003)),
        Provider::Oppo => code == Some(11),
        Provider::Vivo => number(&body["result"]) == Some(10_000),
        _ => false,
    };
    if denied {
        return Outcome::Unavailable;
    }
    if !(200..300).contains(&http_status) {
        return Outcome::Rejected;
    }
    match provider {
        Provider::Apns | Provider::UnifiedPush => Outcome::Accepted,
        Provider::Fcm => {
            if body["name"].as_str().is_some_and(|name| !name.is_empty()) {
                Outcome::Accepted
            } else {
                Outcome::Unknown
            }
        }
        Provider::Huawei => match code {
            Some(80_000_000) => Outcome::Accepted,
            Some(80_100_000) => Outcome::Unknown,
            _ => negative(code),
        },
        Provider::Honor => match code {
            Some(200)
                if body.pointer("/data/sendResult") != Some(&Value::Bool(false))
                    && body
                        .pointer("/data/failTokens")
                        .and_then(Value::as_array)
                        .is_none_or(Vec::is_empty) =>
            {
                Outcome::Accepted
            }
            Some(200 | 299 | 80_100_000) => Outcome::Unknown,
            _ => negative(code),
        },
        Provider::Xiaomi => match code {
            Some(0) if body["result"] == "ok" => Outcome::Accepted,
            Some(66_007) => Outcome::InvalidAddress,
            _ => negative(code),
        },
        Provider::Oppo => match code {
            Some(0) => Outcome::Accepted,
            Some(10_000) => Outcome::InvalidAddress,
            _ => negative(code),
        },
        Provider::Vivo => match number(&body["result"]) {
            Some(0) => Outcome::Accepted,
            Some(10_302) => Outcome::InvalidAddress,
            result => negative(result),
        },
    }
}
fn negative(code: Option<i64>) -> Outcome {
    if code.is_some() {
        Outcome::Rejected
    } else {
        Outcome::Unknown
    }
}
fn number(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| value.as_str()?.parse().ok())
}
