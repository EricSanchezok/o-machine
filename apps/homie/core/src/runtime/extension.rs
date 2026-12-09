// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Placeholder cloud extension catalog service (Phase 1 implementation seam).

use crate::contract::ExtensionItem;

/// Mirrors `ext.list` and declarative `ext.config.*` schemas from the paired `oms` server.
#[derive(Debug, Default)]
pub struct ExtensionService {
    items: Vec<ExtensionItem>,
}

impl ExtensionService {
    /// Constructs an empty [`ExtensionService`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the last known remote extension items.
    pub fn items(&self) -> Vec<ExtensionItem> {
        self.items.clone()
    }
}
