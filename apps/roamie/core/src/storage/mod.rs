// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Mobile offline-first persistence layer: local SQLite cache, offline Outbox queue, preferences,
//! and OS-backed `SecretVault` abstraction (iOS Keychain / Android Keystore).

pub mod cache_repo;
pub mod database;
pub mod migrations;
pub mod outbox_repo;
pub mod secret_vault;
pub mod settings_repo;
