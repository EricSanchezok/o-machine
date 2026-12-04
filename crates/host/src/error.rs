// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Typed error contract for shared host executable primitives.

use std::path::PathBuf;

use thiserror::Error;

/// Standard result alias across [`crate`].
pub type Result<T> = std::result::Result<T, HostError>;

/// Errors returned by shared host filesystem, permission, and terminal rendering primitives.
#[derive(Debug, Error)]
pub enum HostError {
    /// Filesystem or I/O failure.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    /// A sensitive secret file (`signing.key`, `secrets.env`, bearer token) exposes group or other
    /// permission bits on Unix (`mode & 0o077 != 0`).
    #[error(
        "refusing to read '{}' with insecure permissions {mode:04o}; run `chmod 600 {}`",
        path.display(),
        path.display()
    )]
    InsecurePermissions {
        /// Path of the offending secret file.
        path: PathBuf,
        /// Observed POSIX permission bits (`mode & 0o777`).
        mode: u32,
    },

    /// Serialization or encoding error while persisting structured files.
    #[error("serialization error: {0}")]
    Serialization(String),

    /// Invalid input supplied to a host primitive (e.g. unencodable QR payload).
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
}
