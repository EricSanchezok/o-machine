// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

// Exercise the private cache and real response decoder without vendor secrets.
#[path = "../../src/provider/access.rs"]
mod access;
use super::response;

use access::{Access, AccessCache};
use om_ext_push::relay::{Outcome, Provider};
use roamie_push_relay::now_ms;
use serde_json::json;
use std::cell::Cell;

#[derive(Default)]
struct Issuer {
    issued: Cell<u32>,
}

impl Issuer {
    fn issue(&self) -> Access {
        self.issued.set(self.issued.get() + 1);
        Access::new(self.issued.get().to_string(), now_ms(), 3600)
    }
}

#[tokio::test]
async fn permission_errors_keep_cached_access_and_never_repeat_a_submission() {
    for (provider, status, body) in [
        (Provider::Huawei, 403, json!({})),
        (Provider::Honor, 403, json!({"code":403})),
        (Provider::Vivo, 403, json!({"result":10003})),
        (Provider::Oppo, 403, json!({"code":10000})),
        (Provider::Xiaomi, 401, json!({})),
        (Provider::UnifiedPush, 403, json!({})),
        (
            Provider::Apns,
            403,
            json!({"reason":"InvalidProviderToken"}),
        ),
        (
            Provider::Fcm,
            401,
            json!({"error":{"status":"UNAUTHENTICATED","details":[{"errorCode":"THIRD_PARTY_AUTH_ERROR"}]}}),
        ),
    ] {
        let cache = AccessCache::default();
        let issuer = Issuer::default();
        let submissions = Cell::new(0);
        for _ in 0..2 {
            let outcome = cache
                .send(
                    provider,
                    async || Ok(issuer.issue()),
                    async |_| {
                        submissions.set(submissions.get() + 1);
                        Ok((status, body.clone()))
                    },
                )
                .await;
            assert_eq!(outcome, Outcome::Unavailable);
        }
        assert_eq!(issuer.issued.get(), 1, "{provider:?}");
        assert_eq!(submissions.get(), 2, "{provider:?}");
    }
}

#[tokio::test]
async fn only_explicit_token_failures_get_one_retry() {
    for (provider, status, body) in [
        (Provider::Huawei, 401, json!({})),
        (Provider::Honor, 200, json!({"error":{"code":"80200003"}})),
        (Provider::Vivo, 200, json!({"result":"10000"})),
        (Provider::Oppo, 200, json!({"code":11})),
        (
            Provider::Apns,
            403,
            json!({"reason":"ExpiredProviderToken"}),
        ),
        (
            Provider::Fcm,
            401,
            json!({"error":{"status":"UNAUTHENTICATED"}}),
        ),
    ] {
        let cache = AccessCache::default();
        let issuer = Issuer::default();
        let outcome = cache
            .send(
                provider,
                async || Ok(issuer.issue()),
                async |access| {
                    let token = access.value.as_str();
                    assert!(token == "1" || token == "2", "exceeded retry budget");
                    Ok((status, body.clone()))
                },
            )
            .await;
        assert_eq!(outcome, Outcome::Unavailable);
        assert_eq!(issuer.issued.get(), 2, "{provider:?}");
    }
}

#[tokio::test]
async fn old_rejection_cannot_evict_newer_access() {
    let cache = AccessCache::default();
    let issuer = Issuer::default();
    let sent = tokio::sync::Notify::new();
    let renewed = tokio::sync::Notify::new();
    let slow = cache.send(
        Provider::Vivo,
        async || Ok(issuer.issue()),
        async |access| {
            let token = access.value.as_str();
            if token == "1" {
                sent.notify_one();
                renewed.notified().await;
                return Ok((200, json!({"result":10000})));
            }
            assert_eq!(token, "2");
            Ok((200, json!({"result":0})))
        },
    );
    let fast = async {
        sent.notified().await;
        let outcome = cache
            .send(
                Provider::Vivo,
                async || Ok(issuer.issue()),
                async |access| {
                    Ok((
                        200,
                        json!({"result":if access.value.as_str() == "1" {10000} else {0}}),
                    ))
                },
            )
            .await;
        renewed.notify_one();
        outcome
    };
    assert_eq!(
        tokio::join!(slow, fast),
        (Outcome::Accepted, Outcome::Accepted)
    );
    assert_eq!(issuer.issued.get(), 2);
}
