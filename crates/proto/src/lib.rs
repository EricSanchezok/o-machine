// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure serializable domain and three-plane wire contracts for O-Machine.
//!
//! Module dependency order inside `proto` is strictly acyclic:
//! `id` <- `capability` <- `event` <- `hook` <- `identity` <- `wire` <- `observe` <- `compat`.

pub mod capability;
pub mod compat;
pub mod event;
pub mod extension;
pub mod hook;
pub mod id;
pub mod identity;
pub mod observe;
pub mod wire;

pub use bytes::Bytes;
pub use compat::{Upcast, WIRE_SCHEMA_VERSION};
pub use event::Priority;
pub use extension::{
    EXT_CONTROL_NAMESPACE, EXTENSION_MANIFEST_FILE, EXTENSION_MANIFEST_SCHEMA_VERSION,
    ExtensionDetail, ExtensionInstallResult, ExtensionManifest, ExtensionRemoveResult,
    ExtensionRuntimeState, ExtensionSummary,
};
pub use id::{BlobId, BotId, IdError, MACHINE_ID_PREFIX, MachineId, SourceId};
pub use identity::{ExtensionPermissions, PlaneAccess, SyscallAccess, UpcallAccess};

/// Dynamic JSON value shared across structured payloads and arguments.
pub type Value = serde_json::Value;

/// Key-value object map used for extensible metadata and model parameters.
pub type Map<K, V> = serde_json::Map<K, V>;
