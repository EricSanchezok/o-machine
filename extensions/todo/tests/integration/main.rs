// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end integration tests over loopback `GatewayServer`, `WS /v1/extension`
//! (`TokenPolicy::extension(manifest.to_permissions())` with `syscalls = []`), and WAL
//! `SqliteTodoStore`, verifying all acceptance scenarios in Spec 0027
//! (`docs/specs/0027-todo-extension.md`).

mod completion;
mod control_and_signals;
mod exposure_and_linking;
mod harness;
mod lifecycle_and_compaction;

pub(crate) type TestResult = Result<(), Box<dyn std::error::Error>>;
