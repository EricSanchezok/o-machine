// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_roamie_core::storage::{SecretBytes, StorageError, VaultError};

#[test]
fn secrets_and_typed_failures_do_not_expose_payloads() -> Result<(), VaultError> {
    let secret = SecretBytes::new(b"private material".to_vec())?;
    assert_eq!(format!("{secret:?}"), "SecretBytes([redacted])");
    assert!(matches!(
        SecretBytes::new(Vec::new()),
        Err(VaultError::InvalidCredential)
    ));
    let error: StorageError = rusqlite::Error::InvalidColumnName("private material".into()).into();
    assert!(!format!("{error:?} {error}").contains("private material"));
    Ok(())
}
