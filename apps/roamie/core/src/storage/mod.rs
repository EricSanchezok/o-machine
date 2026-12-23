// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Blocking, device-local storage. Keep each connection on a host worker.
//! The domain never opens a database or accesses platform credentials.

mod access;
mod attachment_repo;
mod bot_repo;
mod codec;
mod composition;
mod database;
mod enrollment;
mod error;
mod history_repo;
mod media_cache;
mod media_database;
mod migrations;
mod outbox_repo;
mod progress;
mod secret_vault;
mod session;
mod settings_repo;

pub use attachment_repo::AttachmentRead;
pub use composition::Composition;
pub use database::LocalStore;
pub use error::{StorageError, StorageResult};
pub(crate) use media_cache::Rendition;
pub use outbox_repo::{StagedAttachment, StagedAttachmentMetadata};
pub(crate) use progress::ProgressPin;
pub use secret_vault::{
    CredentialKind, RemovalStatus, SecretBytes, SecretVault, VaultError, VaultSlot,
};
pub use session::StoredSession;
pub use settings_repo::{Pairing, Preferences};

/// Apply the same type and size checks to files, photos and direct Bot media.
pub(crate) fn validate_media(mime: &str, size_bytes: usize) -> StorageResult<mime::Mime> {
    let media_type = mime
        .parse::<mime::Mime>()
        .map_err(|_| crate::RoamieError::InvalidAttachment)?;
    if size_bytes == 0 || media_type.type_() == mime::STAR || media_type.subtype() == mime::STAR {
        return Err(crate::RoamieError::InvalidAttachment.into());
    }
    if size_bytes > proto::DEFAULT_MAX_BLOB_UPLOAD_BYTES {
        return Err(StorageError::MediaTooLarge);
    }
    Ok(media_type)
}
