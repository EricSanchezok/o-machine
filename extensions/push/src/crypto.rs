// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Versioned, fixed-size wake-ups. The relay sees a random route and opaque bytes.
//! Resolve the receipt with an authenticated connection before opening any content.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead as _, KeyInit as _, Payload},
};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

#[derive(Debug, thiserror::Error)]
#[error("Invalid notification credential or hint")]
pub struct InvalidHint;

/// A random route, delivery or receipt identifier. Never a machine or event ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OpaqueId([u8; 16]);

impl OpaqueId {
    pub fn random() -> Self {
        Self(rand::random())
    }

    pub fn parse(value: &str) -> Result<Self, InvalidHint> {
        decode(value).map(Self)
    }

    pub fn encoded(self) -> String {
        URL_SAFE_NO_PAD.encode(self.0)
    }
}

/// Independent capabilities are generated for device administration, relay sending
/// and receipt encryption. None is derived from an OMS bearer token.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct Secret([u8; 32]);

impl Secret {
    pub fn generate() -> Self {
        Self(rand::random())
    }

    pub fn parse(value: &str) -> Result<Self, InvalidHint> {
        decode(value).map(Self)
    }

    pub fn fingerprint(&self) -> Fingerprint {
        Fingerprint(Sha256::digest(self.0.as_slice()).into())
    }

    pub fn matches(&self, fingerprint: &Fingerprint) -> bool {
        self.fingerprint().0.ct_eq(&fingerprint.0).into()
    }

    pub fn encoded(&self) -> Zeroizing<String> {
        Zeroizing::new(URL_SAFE_NO_PAD.encode(&self.0[..]))
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Fingerprint([u8; 32]);

impl Fingerprint {
    pub fn encoded(self) -> String {
        URL_SAFE_NO_PAD.encode(self.0)
    }
}

fn decode<const N: usize>(raw: &str) -> Result<[u8; N], InvalidHint> {
    if raw.len() != (N * 8).div_ceil(6) {
        return Err(InvalidHint);
    }
    let mut bytes = [0; N];
    let written = URL_SAFE_NO_PAD
        .decode_slice(raw, &mut bytes)
        .map_err(|_| InvalidHint)?;
    if written != N {
        return Err(InvalidHint);
    }
    Ok(bytes)
}

macro_rules! encoded_bytes {
    ($type:ident) => {
        impl Serialize for $type {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(&self.encoded())
            }
        }
        impl<'de> Deserialize<'de> for $type {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let value = Zeroizing::new(String::deserialize(deserializer)?);
                decode(&value).map(Self).map_err(D::Error::custom)
            }
        }
    };
}
encoded_bytes!(OpaqueId);
encoded_bytes!(Secret);
encoded_bytes!(Fingerprint);

/// Challenge and notification use different tags and never share a parser fallback.
pub enum Hint {
    Challenge {
        registration: OpaqueId,
        challenge: Secret,
    },
    Notification {
        registration: OpaqueId,
        sealed: [u8; 64],
    },
}

impl Hint {
    pub fn parse(value: &str) -> Result<Self, InvalidHint> {
        let mut parts = value.split('.');
        let prefix = parts.next().ok_or(InvalidHint)?;
        let registration = OpaqueId::parse(parts.next().ok_or(InvalidHint)?)?;
        let body = parts.next().ok_or(InvalidHint)?;
        if parts.next().is_some() {
            return Err(InvalidHint);
        }
        match prefix {
            "c1" => Ok(Self::Challenge {
                registration,
                challenge: Secret::parse(body)?,
            }),
            "n1" => Ok(Self::Notification {
                registration,
                sealed: decode(body)?,
            }),
            _ => Err(InvalidHint),
        }
    }

    pub fn encoded(&self) -> String {
        match self {
            Self::Challenge {
                registration,
                challenge,
            } => format!("c1.{}.{}", registration.encoded(), *challenge.encoded()),
            Self::Notification {
                registration,
                sealed,
            } => format!(
                "n1.{}.{}",
                registration.encoded(),
                URL_SAFE_NO_PAD.encode(sealed)
            ),
        }
    }

    pub fn registration(&self) -> OpaqueId {
        match self {
            Self::Challenge { registration, .. } | Self::Notification { registration, .. } => {
                *registration
            }
        }
    }
}

#[derive(Clone, Copy)]
pub struct Receipt {
    pub id: OpaqueId,
    pub expires_at_ms: i64,
}

fn associated_data(registration: OpaqueId) -> String {
    format!("roamie.notification.v1.{}", registration.encoded())
}

impl Receipt {
    pub fn seal(self, registration: OpaqueId, key: &Secret) -> Result<Hint, InvalidHint> {
        let cipher = XChaCha20Poly1305::new((&key.0).into());
        let nonce: [u8; 24] = rand::random();
        let mut message = [0; 24];
        message[..16].copy_from_slice(&self.id.0);
        message[16..].copy_from_slice(&self.expires_at_ms.to_be_bytes());
        let ciphertext = cipher
            .encrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: &message,
                    aad: associated_data(registration).as_bytes(),
                },
            )
            .map_err(|_| InvalidHint)?;
        let mut sealed = [0; 64];
        sealed[..24].copy_from_slice(&nonce);
        sealed[24..].copy_from_slice(&ciphertext);
        Ok(Hint::Notification {
            registration,
            sealed,
        })
    }

    pub fn open(
        hint: &Hint,
        registration: OpaqueId,
        key: &Secret,
        now_ms: i64,
    ) -> Result<Self, InvalidHint> {
        let Hint::Notification {
            registration: target,
            sealed,
        } = hint
        else {
            return Err(InvalidHint);
        };
        if registration != *target {
            return Err(InvalidHint);
        }
        let nonce: [u8; 24] = sealed[..24].try_into().map_err(|_| InvalidHint)?;
        let cipher = XChaCha20Poly1305::new((&key.0).into());
        let message = cipher
            .decrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: &sealed[24..],
                    aad: associated_data(registration).as_bytes(),
                },
            )
            .map_err(|_| InvalidHint)?;
        if message.len() != 24 {
            return Err(InvalidHint);
        }
        let id = OpaqueId(message[..16].try_into().map_err(|_| InvalidHint)?);
        let expires_at_ms = i64::from_be_bytes(message[16..].try_into().map_err(|_| InvalidHint)?);
        if expires_at_ms <= now_ms {
            return Err(InvalidHint);
        }
        Ok(Self { id, expires_at_ms })
    }
}
