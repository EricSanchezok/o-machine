// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Provider hosts are constants. Only a validated Web Push subscription uses
//! an operator-approved distributor origin. Credentials are never redirected.

use super::{
    account::{Account, MiRegion},
    message, unified,
};
use crate::{Alert, now_ms};
use om_ext_push::relay::{Address, Outcome};
use reqwest::{Client, Request, Version};

pub(super) fn build(
    client: &Client,
    account: &Account,
    token: &str,
    address: &Address,
    alert: &Alert,
) -> Result<Request, Outcome> {
    let ttl = u64::try_from(alert.expires_at_ms.saturating_sub(now_ms()))
        .map_err(|_| Outcome::Rejected)?
        .div_ceil(1000);
    if ttl == 0 {
        return Err(Outcome::Rejected);
    }
    let request = match account {
        Account::Apns { sandbox, .. } => {
            let host = if *sandbox {
                "api.sandbox.push.apple.com"
            } else {
                "api.push.apple.com"
            };
            client
                .post(format!("https://{host}/3/device/{}", address.token))
                .version(Version::HTTP_2)
                .bearer_auth(token)
                .header("apns-topic", &address.application)
                .header("apns-push-type", "alert")
                .header("apns-priority", "10")
                .header(
                    "apns-expiration",
                    alert.expires_at_ms.div_euclid(1000).to_string(),
                )
                .header("apns-collapse-id", alert.delivery.encoded())
                .json(&message::apns(alert))
        }
        Account::Fcm { project, .. } => client
            .post(format!(
                "https://fcm.googleapis.com/v1/projects/{project}/messages:send"
            ))
            .bearer_auth(token)
            .json(&message::fcm(address, alert, ttl)),
        Account::Huawei { app_id, .. } => client
            .post(format!(
                "https://push-api.cloud.huawei.com/v1/{app_id}/messages:send"
            ))
            .bearer_auth(token)
            .json(&message::huawei(address, alert, ttl)),
        Account::Honor { app_id, .. } => client
            .post(format!(
                "https://push-api.cloud.honor.com/api/v1/{app_id}/sendMessage"
            ))
            .header("timestamp", now_ms().to_string())
            .bearer_auth(token)
            .json(&message::honor(address, alert, ttl)),
        Account::Xiaomi {
            channel, region, ..
        } => {
            let host = match region {
                MiRegion::China => "api.xmpush.xiaomi.com",
                MiRegion::Europe => "fr-api.xmpush.global.xiaomi.com",
                MiRegion::India => "idmb-api.xmpush.global.xiaomi.com",
                MiRegion::Singapore => "sgp-api.xmpush.global.xiaomi.com",
            };
            client
                .post(format!("https://{host}/v3/message/regid"))
                .header("authorization", format!("key={token}"))
                .form(&message::xiaomi(address, alert, ttl, channel))
        }
        Account::Oppo {
            channel, category, ..
        } => {
            let payload = message::oppo(address, alert, ttl, channel, category.as_deref());
            client
                .post("https://api.push.oppomobile.com/server/v1/message/notification/unicast")
                .header("auth_token", token)
                .form(&[("message", payload.to_string())])
        }
        Account::Vivo {
            classification,
            category,
            ..
        } => client
            .post("https://api-push.vivo.com.cn/message/send")
            .header("authToken", token)
            .json(&message::vivo(
                address,
                alert,
                ttl,
                *classification,
                category.as_deref(),
            )),
        Account::UnifiedPush { origins, vapid } => {
            return unified::request(address, origins, vapid.as_deref(), alert, ttl);
        }
    };
    request.build().map_err(|_| Outcome::Rejected)
}
