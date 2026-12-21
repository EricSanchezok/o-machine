// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Provider addresses are never persisted as plaintext. An authentication failure
//! cannot cause delivery to a different address.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead as _, KeyInit as _, Payload},
};
use hkdf::Hkdf;
use hmac::{Hmac, Mac as _};
use om_ext_push::{
    crypto::{OpaqueId, Secret},
    relay::Address,
};
use sha2::Sha256;
use zeroize::Zeroizing;

use super::{DbResult, StoreError};

pub(super) struct Sealer {
    address_key: Zeroizing<[u8; 32]>,
    rate_key: Zeroizing<[u8; 32]>,
    verifier: String,
}

impl Sealer {
    pub(super) fn new(key: &Secret) -> DbResult<Self> {
        let mut raw = Zeroizing::new([0u8; 32]);
        URL_SAFE_NO_PAD
            .decode_slice(key.encoded().as_bytes(), &mut raw[..])
            .map_err(|_| StoreError)?;
        let mut address_key = Zeroizing::new([0u8; 32]);
        let mut rate_key = Zeroizing::new([0u8; 32]);
        let derive = Hkdf::<Sha256>::new(Some(b"roamie-push-relay.v1"), &*raw);
        derive
            .expand(b"address", &mut *address_key)
            .map_err(|_| StoreError)?;
        derive
            .expand(b"rate-limit", &mut *rate_key)
            .map_err(|_| StoreError)?;
        Ok(Self {
            address_key,
            rate_key,
            verifier: key.fingerprint().encoded(),
        })
    }

    pub(super) fn verifier(&self) -> &str {
        &self.verifier
    }

    fn cipher(&self) -> XChaCha20Poly1305 {
        XChaCha20Poly1305::new((&*self.address_key).into())
    }

    pub(super) fn peer_key(&self, peer: std::net::IpAddr) -> DbResult<String> {
        self.rate_key(&peer.to_canonical().to_string())
    }

    pub(super) fn rate_key(&self, value: &str) -> DbResult<String> {
        let mut mac = Hmac::<Sha256>::new_from_slice(&*self.rate_key).map_err(|_| StoreError)?;
        mac.update(value.as_bytes());
        Ok(URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes()))
    }

    pub(super) fn seal(&self, registration: OpaqueId, address: &Address) -> DbResult<Vec<u8>> {
        let bytes = Zeroizing::new(serde_json::to_vec(address).map_err(|_| StoreError)?);
        let nonce: [u8; 24] = rand::random();
        let sealed = self
            .cipher()
            .encrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: &bytes,
                    aad: registration.encoded().as_bytes(),
                },
            )
            .map_err(|_| StoreError)?;
        let mut stored = Vec::with_capacity(24 + sealed.len());
        stored.extend_from_slice(&nonce);
        stored.extend_from_slice(&sealed);
        Ok(stored)
    }

    pub(super) fn open(&self, registration: OpaqueId, stored: &[u8]) -> DbResult<Address> {
        let (nonce, sealed) = stored.split_at_checked(24).ok_or(StoreError)?;
        let nonce: [u8; 24] = nonce.try_into().map_err(|_| StoreError)?;
        let bytes = Zeroizing::new(
            self.cipher()
                .decrypt(
                    &XNonce::from(nonce),
                    Payload {
                        msg: sealed,
                        aad: registration.encoded().as_bytes(),
                    },
                )
                .map_err(|_| StoreError)?,
        );
        serde_json::from_slice(&bytes).map_err(|_| StoreError)
    }
}
