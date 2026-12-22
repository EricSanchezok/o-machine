// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Host tool. Resolve the generator and the native library from one Cargo lockfile.

pub mod env;

fn main() {
    uniffi::uniffi_bindgen_main();
}
