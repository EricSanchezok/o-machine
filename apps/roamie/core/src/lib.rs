// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Roamie's host-independent mobile model. Inputs are observations, outputs are data.
//! No socket, clock, task, database or audio device is owned by this crate's domain layer.

pub mod capture;
pub mod contract;
mod domain;
pub mod error;
pub mod layout;
pub mod runtime;
pub mod storage;

pub use domain::{BotTimeline, ChatSession};
pub use error::{RecoveryAction, Result, RoamieError};
