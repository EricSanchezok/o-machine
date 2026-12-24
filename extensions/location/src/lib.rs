// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The mobile client shares only the versioned wire types and precision rules.
pub mod contract;
#[cfg(feature = "host")]
pub mod env;
#[cfg(feature = "host")]
pub mod host;
