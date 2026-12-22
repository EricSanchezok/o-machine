// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A background hint must never cause an arbitrary vault lookup.

use o_machine_roamie_core::{
    runtime::recognizes_notification,
    storage::{SecretBytes, SecretVault, VaultError, VaultSlot},
};
use om_ext_push::crypto::{Hint, OpaqueId, Secret};
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Default)]
struct LockedVault(AtomicUsize);

impl SecretVault for LockedVault {
    fn read(&self, slot: &VaultSlot) -> Result<Option<SecretBytes>, VaultError> {
        assert_eq!(
            slot.account(),
            "roamie-v1-1234567890abcdef1234567890abcdef-push"
        );
        self.0.fetch_add(1, Ordering::Relaxed);
        Err(VaultError::Locked)
    }

    fn replace(&self, _: &VaultSlot, _: &SecretBytes) -> Result<(), VaultError> {
        panic!("background inspection attempted to write credentials")
    }

    fn delete(&self, _: &VaultSlot) -> Result<(), VaultError> {
        panic!("background inspection attempted to delete credentials")
    }
}

#[test]
fn only_a_well_formed_hint_and_local_pairing_can_read_a_push_slot() {
    let instance = "1234567890abcdef1234567890abcdef";
    let vault = LockedVault::default();
    let hint = Hint::Challenge {
        registration: OpaqueId::random(),
        challenge: Secret::generate(),
    }
    .encoded();
    for malformed in [
        "",
        "1234",
        "0000000000000000000000000-bearer",
        "1234567890ABCDEF1234567890ABCDEF",
    ] {
        assert!(!recognizes_notification(&vault, malformed, &hint, &[]));
    }
    for malformed in [
        "",
        "roamie://notification/",
        "c1.x.y",
        "n1.x.y",
        &format!("{hint}.trailing"),
    ] {
        assert!(!recognizes_notification(&vault, instance, malformed, &[]));
    }
    assert_eq!(vault.0.load(Ordering::Relaxed), 0);
    assert!(!recognizes_notification(&vault, instance, &hint, &[]));
    assert_eq!(vault.0.load(Ordering::Relaxed), 1);
}
