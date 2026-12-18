// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single authoritative process environment registry for `om-ext-push` (`oms-ext-push` and
//! `om-push`).
//!
//! Architectural invariant: this module is the only file in `extensions/push/src/` permitted to
//! read `std::env` (enforced deterministically by `scripts/verify-rust-hygiene.mjs`).

pub use host::env::EnvVarSpec;

/// Authoritative `OMACHINE_PUSH_*` environment variable descriptors for `om-ext-push`.
pub const ENV_SPECS: &[EnvVarSpec] = &[];
