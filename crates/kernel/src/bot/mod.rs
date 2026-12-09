// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Stateful specialist `Bot` lifecycle engine, 4-zone context projection, and rolling compaction.

mod compactor;
mod context;
mod pool;
mod prompt;

pub use pool::{BotConfig, BotPool, BotSender};

pub(crate) use pool::BotPoolInit;
