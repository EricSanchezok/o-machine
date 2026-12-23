// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Modular unit test suite for `om-ext-browser` (security guards, master key + AEAD vault +
//! RFC 6238 TOTP, multi-tab scheduling, ordered action delivery, `BeforeInfer` `Zone 3A` hook,
//! and idle hibernation invariants).

#[cfg(feature = "client")]
mod cli;
mod security;
mod session;
mod vault;
