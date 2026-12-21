// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use om_ext_push::relay::{Outcome, Provider};
use roamie_push_relay::provider::classify;
use serde_json::json;

#[test]
fn expired_access_is_distinct_from_a_bad_address_or_ambiguous_delivery() {
    for (platform, body) in [
        (Provider::Huawei, json!({"code":"80200003"})),
        (Provider::Huawei, json!({"error":{"code":80_200_001}})),
        (Provider::Honor, json!({"code":"80200001"})),
        (Provider::Honor, json!({"code":80_200_003})),
        (Provider::Oppo, json!({"code":11})),
        (Provider::Vivo, json!({"result":"10000"})),
    ] {
        assert_eq!(
            classify(platform, 200, &body),
            Outcome::Unavailable,
            "{platform:?}"
        );
        assert_eq!(classify(platform, 502, &body), Outcome::Unknown);
    }
    assert_eq!(
        classify(Provider::Oppo, 200, &json!({"code":10000})),
        Outcome::InvalidAddress
    );
    assert_eq!(
        classify(Provider::Honor, 403, &json!({})),
        Outcome::Unavailable
    );
}

#[test]
fn verify_transport_and_business_outcomes_independently() {
    for (provider, status, body, expected) in [
        (Provider::Apns, 200, json!(null), Outcome::Accepted),
        (
            Provider::Apns,
            410,
            json!({"reason":"Unregistered"}),
            Outcome::InvalidAddress,
        ),
        (
            Provider::Apns,
            403,
            json!({"reason":"ExpiredProviderToken"}),
            Outcome::Unavailable,
        ),
        (
            Provider::Fcm,
            200,
            json!({"name":"projects/project/messages/test"}),
            Outcome::Accepted,
        ),
        (
            Provider::Fcm,
            404,
            json!({"error":{"details":[{"errorCode":"UNREGISTERED"}]}}),
            Outcome::InvalidAddress,
        ),
        (Provider::Fcm, 404, json!({}), Outcome::Rejected),
        (
            Provider::Huawei,
            200,
            json!({"code":"80000000"}),
            Outcome::Accepted,
        ),
        (
            Provider::Huawei,
            200,
            json!({"code":"80300007"}),
            Outcome::InvalidAddress,
        ),
        (
            Provider::Honor,
            200,
            json!({"code":200,"data":{"sendResult":true,"failTokens":[]}}),
            Outcome::Accepted,
        ),
        (
            Provider::Honor,
            200,
            json!({"code":200,"data":{"failTokens":["one"]}}),
            Outcome::Unknown,
        ),
        (Provider::Honor, 200, json!({"code":299}), Outcome::Unknown),
        (
            Provider::Honor,
            200,
            json!({"code":80_300_007}),
            Outcome::InvalidAddress,
        ),
        (
            Provider::Xiaomi,
            200,
            json!({"result":"ok","code":0}),
            Outcome::Accepted,
        ),
        (
            Provider::Xiaomi,
            200,
            json!({"code":66007}),
            Outcome::InvalidAddress,
        ),
        (Provider::Oppo, 200, json!({"code":0}), Outcome::Accepted),
        (
            Provider::Oppo,
            200,
            json!({"code":10000}),
            Outcome::InvalidAddress,
        ),
        (Provider::Vivo, 200, json!({"result":0}), Outcome::Accepted),
        (
            Provider::Vivo,
            200,
            json!({"result":10302}),
            Outcome::InvalidAddress,
        ),
        (Provider::UnifiedPush, 201, json!(null), Outcome::Accepted),
        (
            Provider::UnifiedPush,
            410,
            json!(null),
            Outcome::InvalidAddress,
        ),
    ] {
        assert_eq!(classify(provider, status, &body), expected);
        assert_eq!(classify(provider, 429, &body), Outcome::Retryable);
        assert_eq!(classify(provider, 503, &body), Outcome::Unknown);
    }
}
