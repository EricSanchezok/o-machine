// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Short-lived service credentials are cached per account. There is no
//! cross-provider retry. An authentication exchange never submits a message.

use jsonwebtoken::{Algorithm, Header, encode};
use om_ext_push::relay::Outcome;
use reqwest::{Client, RequestBuilder};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

use super::{account::Account, read_response};
use crate::now_ms;

const GOOGLE_TOKEN: &str = "https://oauth2.googleapis.com/token";
const HUAWEI_TOKEN: &str = "https://oauth-login.cloud.huawei.com/oauth2/v3/token";
const HONOR_TOKEN: &str = "https://iam.developer.honor.com/auth/token";
const OPPO_TOKEN: &str = "https://api.push.oppomobile.com/server/v1/auth";
const VIVO_TOKEN: &str = "https://api-push.vivo.com.cn/message/auth";

#[derive(Clone)]
pub(super) struct Access {
    pub value: Zeroizing<String>,
    pub refresh_at_ms: i64,
}

impl Access {
    fn new(value: String, now: i64, seconds: i64) -> Self {
        Self {
            value: Zeroizing::new(value),
            refresh_at_ms: now.saturating_add(seconds.saturating_mul(1000)),
        }
    }
}

pub(super) async fn authorize(client: &Client, account: &Account) -> Result<Access, Outcome> {
    let now = now_ms();
    let issued = now.div_euclid(1000);
    match account {
        Account::Apns {
            team,
            key_id,
            signing_key,
            ..
        } => {
            let mut header = Header::new(Algorithm::ES256);
            header.kid = Some(key_id.clone());
            let token = encode(&header, &json!({"iss":team,"iat":issued}), signing_key)
                .map_err(|_| Outcome::Unavailable)?;
            Ok(Access::new(token, now, 45 * 60))
        }
        Account::Fcm {
            email, signing_key, ..
        } => {
            let claims = json!({
                "iss":email,"scope":"https://www.googleapis.com/auth/firebase.messaging",
                "aud":GOOGLE_TOKEN,"iat":issued,"exp":issued+3600
            });
            let jwt = Zeroizing::new(
                encode(&Header::new(Algorithm::RS256), &claims, signing_key)
                    .map_err(|_| Outcome::Unavailable)?,
            );
            exchange(
                client.post(GOOGLE_TOKEN).form(&[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
                    ("assertion", jwt.as_str()),
                ]),
                "/access_token",
                now,
                3600,
            )
            .await
        }
        Account::Huawei {
            client_id,
            client_secret,
            ..
        }
        | Account::Honor {
            client_id,
            client_secret,
            ..
        } => {
            let endpoint = if matches!(account, Account::Huawei { .. }) {
                HUAWEI_TOKEN
            } else {
                HONOR_TOKEN
            };
            exchange(
                client.post(endpoint).form(&[
                    ("grant_type", "client_credentials"),
                    ("client_id", client_id.as_str()),
                    ("client_secret", client_secret.as_str()),
                ]),
                "/access_token",
                now,
                3600,
            )
            .await
        }
        Account::Xiaomi { secret, .. } => Ok(Access {
            value: secret.clone(),
            refresh_at_ms: i64::MAX,
        }),
        Account::Oppo {
            app_key,
            master_secret,
            ..
        } => authorize_oppo(client, app_key, master_secret, now).await,
        Account::Vivo {
            app_id,
            app_key,
            app_secret,
            ..
        } => authorize_vivo(client, *app_id, app_key, app_secret, now).await,
        Account::UnifiedPush { .. } => Ok(Access::new(String::new(), now, 3600)),
    }
}

async fn exchange(
    request: RequestBuilder,
    pointer: &str,
    now: i64,
    default_seconds: i64,
) -> Result<Access, Outcome> {
    let response = request.send().await.map_err(|_| Outcome::Retryable)?;
    if response.status().is_server_error() || response.status().as_u16() == 429 {
        return Err(Outcome::Retryable);
    }
    if !response.status().is_success() {
        return Err(Outcome::Unavailable);
    }
    let mut payload = read_response(response).await.ok_or(Outcome::Unavailable)?;
    let expires = payload
        .get("expires_in")
        .and_then(Value::as_i64)
        .unwrap_or(default_seconds);
    let token = payload.pointer_mut(pointer).map(Value::take);
    let Some(Value::String(token)) = token else {
        return Err(Outcome::Unavailable);
    };
    if token.is_empty()
        || token.len() > 8192
        || !token.bytes().all(|c| c.is_ascii_graphic())
        || expires <= 0
    {
        return Err(Outcome::Unavailable);
    }
    Ok(Access::new(
        token,
        now,
        (expires.min(default_seconds) - 90).max(1),
    ))
}

async fn authorize_oppo(
    client: &Client,
    app_key: &str,
    master_secret: &str,
    now: i64,
) -> Result<Access, Outcome> {
    let signature = data_encoding::HEXLOWER.encode(
        &Sha256::new()
            .chain_update(app_key.as_bytes())
            .chain_update(now.to_string())
            .chain_update(master_secret.as_bytes())
            .finalize(),
    );
    exchange(
        client.post(OPPO_TOKEN).form(&[
            ("app_key", app_key),
            ("timestamp", &now.to_string()),
            ("sign", &signature),
        ]),
        "/data/auth_token",
        now,
        7200,
    )
    .await
}

async fn authorize_vivo(
    client: &Client,
    app_id: u64,
    app_key: &str,
    app_secret: &str,
    now: i64,
) -> Result<Access, Outcome> {
    // vivo's UPS authentication endpoint mandates this exact legacy format.
    // It is confined to the HTTPS token exchange.
    let signature = data_encoding::HEXLOWER.encode(
        &md5::Md5::new()
            .chain_update(app_id.to_string())
            .chain_update(app_key.as_bytes())
            .chain_update(now.to_string())
            .chain_update(app_secret.as_bytes())
            .finalize(),
    );
    exchange(
        client.post(VIVO_TOKEN).json(&json!({
            "appId":app_id,"appKey":app_key,"timestamp":now,"sign":signature,
        })),
        "/authToken",
        now,
        7200,
    )
    .await
}
