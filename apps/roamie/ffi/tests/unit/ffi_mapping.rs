// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_roamie_core::{RoamieError, runtime, storage::VaultError};
use o_machine_roamie_ffi::{
    BridgeError, FailureCode, RecoveryAction,
    callbacks::VaultFailure,
    types::{RuntimeStatus, UploadId},
};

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

#[test]
fn native_identifiers_and_revision_counters_keep_every_decimal_digit() -> Result<(), RoamieError> {
    let message = u128::MAX.to_string();
    let attachment = (u128::MAX - 1).to_string();
    let id = runtime::UploadId::try_from(UploadId {
        message: message.clone(),
        attachment: attachment.clone(),
    })?;
    let native = UploadId::from(id);
    assert_eq!(native.message, message);
    assert_eq!(native.attachment, attachment);
    let status = RuntimeStatus::from(runtime::RuntimeStatus {
        bot_revision: u64::MAX,
        upload_revision: u64::MAX - 1,
        ..Default::default()
    });
    assert_eq!(status.bot_revision, u64::MAX.to_string());
    assert_eq!(status.upload_revision, (u64::MAX - 1).to_string());
    Ok(())
}

#[test]
fn native_uploads_reject_noncanonical_ids_before_dispatch() {
    for rejected in [
        "",
        "0",
        "01",
        "+1",
        " 1",
        "1e2",
        "340282366920938463463374607431768211456",
    ] {
        let id = UploadId {
            message: "1".into(),
            attachment: rejected.into(),
        };
        assert_eq!(
            runtime::UploadId::try_from(id),
            Err(RoamieError::InvalidIdentifier)
        );
    }
}

#[test]
fn native_failures_expose_recovery_without_parser_diagnostics() {
    let error = BridgeError::from(proto::IdError::InvalidFormat("private diagnostic"));
    assert_eq!(error.failure().code, FailureCode::InvalidIdentifier);
    assert_eq!(error.failure().recovery, RecoveryAction::CorrectInput);
    assert!(!format!("{error:?} {error}").contains("private diagnostic"));
}
