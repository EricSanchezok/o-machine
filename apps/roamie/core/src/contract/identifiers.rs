// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Positive identifiers cross the mobile bridge as canonical decimal strings.
//! Distinct types prevent accidentally cancelling a turn with a channel event ID.

use std::num::{NonZeroU64, NonZeroU128};

use serde::{Deserialize, Serialize};

use crate::{Result, RoamieError};

macro_rules! identifier {
    ($name:ident, $number:ty, $nonzero:ty) => {
        #[derive(
            Debug, Copy, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
        )]
        #[serde(try_from = "String", into = "String")]
        pub struct $name($nonzero);

        impl $name {
            pub fn new(value: $number) -> Result<Self> {
                <$nonzero>::new(value)
                    .map(Self)
                    .ok_or(RoamieError::InvalidIdentifier)
            }

            pub const fn get(self) -> $number {
                self.0.get()
            }
        }

        impl TryFrom<String> for $name {
            type Error = RoamieError;

            fn try_from(raw: String) -> Result<Self> {
                if raw.starts_with('0') || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
                    return Err(RoamieError::InvalidIdentifier);
                }
                raw.parse()
                    .map(Self)
                    .map_err(|_| RoamieError::InvalidIdentifier)
            }
        }

        impl From<$name> for String {
            fn from(id: $name) -> Self {
                id.get().to_string()
            }
        }
    };
}

identifier!(BotEventId, u64, NonZeroU64);
identifier!(ChannelEventId, u64, NonZeroU64);
identifier!(TurnId, u64, NonZeroU64);
identifier!(SessionGeneration, u64, NonZeroU64);
identifier!(VoiceOperationId, u64, NonZeroU64);
identifier!(LocalMessageId, u128, NonZeroU128);
identifier!(LocalAttachmentId, u128, NonZeroU128);

impl LocalMessageId {
    /// The host allocates a unique ID once per submission, before an outbox transaction.
    pub fn idempotency_key(self) -> String {
        format!("roamie-{:032x}", self.get())
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        let raw = key.strip_prefix("roamie-")?;
        if raw.len() != 32
            || !raw
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return None;
        }
        Self::new(u128::from_str_radix(raw, 16).ok()?).ok()
    }
}
