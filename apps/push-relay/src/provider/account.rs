// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use crate::config::{Route, read_private};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::EncodingKey;
use om_ext_push::relay::{Provider, parse_origin};
use serde::{Deserialize, de::DeserializeOwned};
use web_push_native::jwt_simple::algorithms::ES256KeyPair;
use zeroize::Zeroizing;

pub(super) enum Account {
    Apns {
        team: String,
        key_id: String,
        signing_key: EncodingKey,
        sandbox: bool,
    },
    Fcm {
        project: String,
        email: String,
        signing_key: EncodingKey,
    },
    Huawei {
        app_id: String,
        client_id: String,
        client_secret: Zeroizing<String>,
    },
    Honor {
        app_id: String,
        client_id: String,
        client_secret: Zeroizing<String>,
    },
    Xiaomi {
        secret: Zeroizing<String>,
        region: MiRegion,
        channel: String,
    },
    Oppo {
        app_key: Zeroizing<String>,
        master_secret: Zeroizing<String>,
        channel: String,
        category: Option<String>,
    },
    Vivo {
        app_id: u64,
        app_key: Zeroizing<String>,
        app_secret: Zeroizing<String>,
        category: Option<String>,
        classification: u8,
    },
    UnifiedPush {
        origins: Vec<String>,
        vapid: Option<Box<Vapid>>,
    },
}

pub(super) struct Vapid {
    pub key: ES256KeyPair,
    pub contact: String,
}

#[derive(Deserialize, Clone, Copy, Default)]
#[serde(rename_all = "snake_case")]
pub(super) enum MiRegion {
    #[default]
    China,
    Europe,
    India,
    Singapore,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Apple {
    team_id: String,
    key_id: String,
    private_key: String,
    sandbox: bool,
}
#[derive(Deserialize)]
struct Google {
    project_id: String,
    client_email: String,
    private_key: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OAuth {
    app_id: String,
    client_id: String,
    client_secret: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MiPush {
    app_secret: String,
    #[serde(default)]
    region: MiRegion,
    channel_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Oppo {
    app_key: String,
    master_secret: String,
    channel_id: String,
    category: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Vivo {
    app_id: u64,
    app_key: String,
    app_secret: String,
    category: Option<String>,
    classification: u8,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UnifiedPush {
    allowed_origins: Vec<String>,
    vapid_private_key: Option<String>,
    contact: Option<String>,
}

fn parse<T: DeserializeOwned>(raw: &str) -> Option<T> {
    serde_json::from_str(raw).ok()
}

fn identifier(value: String) -> Option<String> {
    ((1..=160).contains(&value.len())
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.')))
    .then_some(value)
}

fn secret(value: String) -> Option<Zeroizing<String>> {
    ((1..=4096).contains(&value.len()) && value.bytes().all(|c| c.is_ascii_graphic()))
        .then(|| Zeroizing::new(value))
}

impl Account {
    pub(super) fn load(route: &Route) -> Option<Self> {
        let raw = read_private(&route.credentials_file)?;
        let account = match route.provider {
            Provider::Apns => {
                let auth: Apple = parse(&raw)?;
                Self::Apns {
                    team: identifier(auth.team_id)?,
                    key_id: identifier(auth.key_id)?,
                    signing_key: EncodingKey::from_ec_pem(
                        Zeroizing::new(auth.private_key).as_bytes(),
                    )
                    .ok()?,
                    sandbox: auth.sandbox,
                }
            }
            Provider::Fcm => {
                let auth: Google = parse(&raw)?;
                if !auth.client_email.contains('@') {
                    return None;
                }
                Self::Fcm {
                    project: identifier(auth.project_id)?,
                    email: auth.client_email,
                    signing_key: EncodingKey::from_rsa_pem(
                        Zeroizing::new(auth.private_key).as_bytes(),
                    )
                    .ok()?,
                }
            }
            Provider::Huawei | Provider::Honor => {
                let auth: OAuth = parse(&raw)?;
                let app_id = identifier(auth.app_id)?;
                let client_id = identifier(auth.client_id)?;
                let client_secret = secret(auth.client_secret)?;
                if route.provider == Provider::Huawei {
                    Self::Huawei {
                        app_id,
                        client_id,
                        client_secret,
                    }
                } else {
                    Self::Honor {
                        app_id,
                        client_id,
                        client_secret,
                    }
                }
            }
            Provider::Xiaomi => {
                let auth: MiPush = parse(&raw)?;
                Self::Xiaomi {
                    secret: secret(auth.app_secret)?,
                    region: auth.region,
                    channel: identifier(auth.channel_id)?,
                }
            }
            Provider::Oppo => {
                let auth: Oppo = parse(&raw)?;
                Self::Oppo {
                    app_key: secret(auth.app_key)?,
                    master_secret: secret(auth.master_secret)?,
                    channel: identifier(auth.channel_id)?,
                    category: auth.category,
                }
            }
            Provider::Vivo => {
                let auth: Vivo = parse(&raw)?;
                if auth.app_id == 0 || auth.classification > 1 {
                    return None;
                }
                Self::Vivo {
                    app_id: auth.app_id,
                    app_key: secret(auth.app_key)?,
                    app_secret: secret(auth.app_secret)?,
                    classification: auth.classification,
                    category: auth.category,
                }
            }
            Provider::UnifiedPush => Self::unified_push(parse(&raw)?)?,
        };
        Some(account)
    }

    fn unified_push(auth: UnifiedPush) -> Option<Self> {
        let origins: Vec<_> = auth
            .allowed_origins
            .iter()
            .map(|raw| parse_origin(raw))
            .collect::<Option<_>>()?;
        if origins.is_empty() {
            return None;
        }
        let vapid = match (auth.vapid_private_key, auth.contact) {
            (None, None) => None,
            (Some(private), Some(contact))
                if contact.starts_with("https://") || contact.starts_with("mailto:") =>
            {
                let raw = Zeroizing::new(
                    URL_SAFE_NO_PAD
                        .decode(Zeroizing::new(private).as_bytes())
                        .ok()?,
                );
                Some(Vapid {
                    key: ES256KeyPair::from_bytes(&raw).ok()?,
                    contact,
                })
            }
            _ => return None,
        };

        Some(Self::UnifiedPush {
            origins,
            vapid: vapid.map(Box::new),
        })
    }
}
