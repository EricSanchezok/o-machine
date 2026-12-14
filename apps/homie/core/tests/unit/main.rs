// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

mod bot_thread;
mod chat_state;
mod contracts;
mod image_compress;
mod layout_and_env;
mod pet_placement;
mod reducer;
mod runtime_avatar;
mod store;
mod ts_bindings_parity;
mod workspace;

pub type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
