// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Foreground scheduling, `ContextHook` projection, three-plane `Gateway`, and top-level `Kernel`.

mod auth;
mod builtins;
mod context;
mod control;
mod gateway;
mod kernel;
mod queue;

pub use auth::TokenPolicy;
pub use context::{
    ContextHook, DefaultContextHook, RuntimeView, align_context_items, compact_context_for_overflow,
};
pub use gateway::{DataSession, Gateway};
pub use kernel::{Kernel, KernelConfig};
pub use queue::{Interrupt, InterruptKind, InterruptQueue, Priority};
