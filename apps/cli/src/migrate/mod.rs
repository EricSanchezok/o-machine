// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Client-side host registry migrations for `om` (`~/.o-machine/machines.toml`).

pub mod machines;

pub use machines::{
    MachinesMigrationOutcome, PreparedMachinesToml, load_and_migrate_machines_file,
    migrate_machines_file_if_needed, prepare_machines_toml,
};
