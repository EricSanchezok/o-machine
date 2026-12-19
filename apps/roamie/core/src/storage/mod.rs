// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Blocking, device-local storage. Keep each connection on a host worker.
//! The domain never opens a database or accesses platform credentials.

mod bot_repo;
mod codec;
mod database;
mod enrollment;
mod error;
mod history_repo;
mod media_cache;
mod media_database;
mod migrations;
mod outbox_repo;
mod secret_vault;
mod session;
mod settings_repo;

pub use database::LocalStore;
pub use error::{StorageError, StorageResult};
pub use outbox_repo::StagedAttachment;
pub use secret_vault::{
    CredentialKind, RemovalStatus, SecretBytes, SecretVault, VaultError, VaultSlot,
};
pub use session::StoredSession;
pub use settings_repo::{Pairing, Preferences};
