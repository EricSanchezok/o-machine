// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Never propagate OS, database or serialization diagnostics across the host boundary.

use rusqlite::ErrorCode;
use thiserror::Error;

use super::VaultError;
use crate::RoamieError;

pub type StorageResult<T> = Result<T, StorageError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum StorageError {
    #[error(transparent)]
    Domain(#[from] RoamieError),
    #[error(transparent)]
    Vault(#[from] VaultError),
    #[error("local storage is unavailable")]
    Unavailable,
    #[error("local storage is busy")]
    Busy,
    #[error("the file belongs to a different application")]
    ForeignDatabase,
    #[error("this database needs a newer version of Roamie")]
    UpgradeRequired,
    #[error("the stored data is inconsistent")]
    Corrupt,
    #[error("the pairing is no longer present")]
    PairingRemoved,
    #[error("the pairing already exists")]
    AlreadyPaired,
    #[error("reload the session before continuing")]
    ReloadRequired,
    #[error("the pairing still has {count} pending deliveries")]
    PendingDeliveries { count: u64 },
    #[error("the media exceeds the storage limit")]
    MediaTooLarge,
    #[error("a bounded history window is required")]
    InvalidWindow,
}

impl From<rusqlite::Error> for StorageError {
    fn from(error: rusqlite::Error) -> Self {
        match error.sqlite_error_code() {
            Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => Self::Busy,
            Some(ErrorCode::DiskFull) => RoamieError::StorageCapacityExceeded.into(),
            Some(
                ErrorCode::DatabaseCorrupt
                | ErrorCode::NotADatabase
                | ErrorCode::ConstraintViolation
                | ErrorCode::TypeMismatch,
            )
            | None => Self::Corrupt,
            _ => Self::Unavailable,
        }
    }
}

impl From<std::io::Error> for StorageError {
    fn from(error: std::io::Error) -> Self {
        if error.kind() == std::io::ErrorKind::StorageFull {
            RoamieError::StorageCapacityExceeded.into()
        } else {
            Self::Unavailable
        }
    }
}
