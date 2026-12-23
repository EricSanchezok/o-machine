// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

mod attachments;
mod blob_protocol;
mod bots_and_extensions;
mod chat_and_blobs;
mod harness;
mod interactive_answers;
mod machine_and_session;
mod oracle;
mod preview_cache;
mod workspace_sidecar;

pub type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
