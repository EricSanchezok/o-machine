// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pluggable remote push transport boundary (`trait PushProvider`) isolating vendor protocols
//! behind a unified delivery interface.

pub mod apns;
pub mod fcm;
pub mod relay;
pub mod unified_push;
pub mod web_push;
