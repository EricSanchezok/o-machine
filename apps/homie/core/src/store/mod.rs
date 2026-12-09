// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Local persistence boundary for `apps/homie` (`~/.o-machine-homie/`).
//!
//! Kept self-contained inside `apps/homie/core` with zero modifications to `crates/sdk` or
//! `apps/cli`. File persistence lands in Phase 1.

use crate::layout::HomieLayout;

/// Handle owning Homie's partitioned local filesystem layout.
#[derive(Debug, Clone)]
pub struct HomieStore {
    layout: HomieLayout,
}

impl HomieStore {
    /// Constructs a [`HomieStore`] bound to `layout`.
    pub const fn new(layout: HomieLayout) -> Self {
        Self { layout }
    }

    /// Returns the underlying [`HomieLayout`].
    #[inline]
    pub const fn layout(&self) -> &HomieLayout {
        &self.layout
    }
}
