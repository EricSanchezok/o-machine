// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Typed native adapters for the mobile runtime. Keep `UniFFI` out of the domain.

uniffi::setup_scaffolding!();

#[cfg(target_os = "android")]
pub mod android;
pub mod callbacks;
pub mod capture;
mod error;
mod executor;
pub mod extension_entry;
pub mod file_export;
pub mod runtime_handle;
pub mod types;

pub use error::{BridgeError, Failure, FailureCode, RecoveryAction};
pub use runtime_handle::*;
