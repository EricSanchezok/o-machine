// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure-Rust, zero-GUI, offline-first mobile domain core for Roamie (`o-machine-roamie-core`).
//!
//! Built directly atop `crates/proto` and `crates/sdk` with zero coupling to `apps/homie` or
//! `crates/kernel`, and zero direct `std::env` reads.

pub mod contract;
pub mod error;
pub mod layout;
pub mod runtime;
pub mod storage;
