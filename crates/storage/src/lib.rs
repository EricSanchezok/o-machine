// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Feature-gated persistence backends implementing O-Machine's five microkernel storage boundaries
//! (`EventStore`, `BotStore`, `StateStore`, `BlobStore`, `Telemetry`).
//!
//! Backends live in horizontal, feature-gated submodules (`in_memory`, and future `sqlite`, `fs`,
//! `postgres`, `s3`) unified by [`StorageBundle`] and shared SHA-256 content addressing in
//! [`digest`].

mod bundle;
pub mod digest;

#[cfg(feature = "in-memory")]
pub mod in_memory;

pub use bundle::StorageBundle;
pub use digest::{BLOB_ID_PREFIX, content_blob_id, sha256_bytes, sha256_hex};

#[cfg(feature = "in-memory")]
pub use in_memory::InMemoryStorage;
