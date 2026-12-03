// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Library facade for `o-machine-server`, exposing configuration, `0600` identity keystore,
//! terminal QR rendering, and the embeddable/testable [`RunningServer`] runtime.

pub mod config;
pub mod error;
pub mod keystore;
pub mod qr;
pub mod runtime;

pub use config::{CONFIG_FILE_NAME, ServerFileConfig};
pub use error::{Result, ServerError};
pub use keystore::{
    IDENTITY_LOG_FILE, IDENTITY_PROFILE_FILE, InitOrLoadOutcome, LoadedIdentity, RotatedKeystore,
    SIGNING_KEY_FILE, init_identity, init_or_load_identity, is_initialized, load_identity,
    load_public_identity, persist_profile, rotate_offline,
};
pub use qr::render_terminal_qr;
pub use runtime::{BootstrapPairing, RunningServer, StartOptions};
