// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Remote API-first System-1 Cerebellum protocol drivers, multi-model registry, and catalog.

pub(crate) mod catalog;
pub(crate) mod driver;
pub(crate) mod registry;

pub(crate) use catalog::builtin_cerebellum_catalog;
pub(crate) use registry::{CerebellumRegistry, ResolvedCerebellum, StepExecutionError};
