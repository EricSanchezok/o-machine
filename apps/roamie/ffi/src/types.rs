// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Owned Swift and Kotlin values. Numeric identities use the domain's canonical decimal strings.

// Keep the full variant list visible and fail compilation on a new source variant.
macro_rules! mirror_enum {
    ($name:ident, $source:path, $($variant:ident),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
        pub enum $name { $($variant),+ }

        impl From<$source> for $name {
            fn from(value: $source) -> Self {
                use $source as Source;
                match value { $(Source::$variant => Self::$variant),+ }
            }
        }

        impl From<$name> for $source {
            fn from(value: $name) -> Self {
                match value { $($name::$variant => Self::$variant),+ }
            }
        }
    };
}

mod bot;
mod chat;
mod host;
mod status;
mod voice;

pub use bot::*;
pub use chat::*;
pub use host::*;
pub use status::*;
pub use voice::*;

mirror_enum!(BlobDisposition, proto::BlobDisposition, Inline, Attachment);
