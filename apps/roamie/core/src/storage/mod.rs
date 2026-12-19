// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Mobile offline-first persistence layer: local SQLite cache, offline Outbox queue, preferences,
//! and OS-backed `SecretVault` abstraction (iOS Keychain / Android Keystore).

mod cache_repo;
mod database;
mod migrations;
mod outbox_repo;
mod secret_vault;
mod settings_repo;
