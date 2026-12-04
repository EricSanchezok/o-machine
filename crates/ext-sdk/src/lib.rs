// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared daemon (`daemon` feature) and companion CLI (`cli` feature) foundation for O-Machine
//! out-of-process extensions (`oms-ext-*` and `om-*`) with zero `kernel` dependency and zero
//! direct `std::env` access.

#[cfg(feature = "daemon")]
pub mod daemon;

#[cfg(feature = "cli")]
pub mod cli;
