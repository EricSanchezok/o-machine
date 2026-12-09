// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared Tauri managed application state wrapping [`o_machine_homie_core::HomieRuntime`].

use std::path::PathBuf;
use std::sync::Arc;

use o_machine_homie_core::{HomieLayout, HomieRuntime};

/// Managed desktop application state injected into Tauri IPC commands.
#[derive(Debug, Clone)]
pub struct HomieAppState {
    runtime: Arc<HomieRuntime>,
}

impl HomieAppState {
    /// Initializes a new [`HomieAppState`] rooted at `homie_dir`.
    pub fn new(homie_dir: PathBuf) -> Self {
        let layout = HomieLayout::new(homie_dir);
        Self {
            runtime: Arc::new(HomieRuntime::new(layout)),
        }
    }

    /// Borrows the underlying pure-Rust [`HomieRuntime`].
    #[inline]
    pub fn runtime(&self) -> &HomieRuntime {
        &self.runtime
    }
}
