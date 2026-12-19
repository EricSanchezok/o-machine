// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_roamie_core::storage::VaultError;
use o_machine_roamie_ffi::callbacks::VaultFailure;

#[test]
fn native_lock_and_invalid_item_have_distinct_recovery_paths() {
    for (native, domain) in [
        (VaultFailure::Locked, VaultError::Locked),
        (VaultFailure::Unavailable, VaultError::Unavailable),
        (
            VaultFailure::InvalidCredential,
            VaultError::InvalidCredential,
        ),
    ] {
        assert_eq!(VaultError::from(native), domain);
    }
}
