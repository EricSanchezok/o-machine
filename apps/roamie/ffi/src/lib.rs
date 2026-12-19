// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Thin `UniFFI` bridge (`o-machine-roamie-ffi`) compiling `o-machine-roamie-core` into iOS
//! `RoamieCore.xcframework` and Android `libo_machine_roamie_ffi.so`.
//!
//! Shared by both the main Roamie app (via thin Swift/Kotlin Expo Modules) and out-of-process OS
//! extensions (iOS Notification Service / Share Extensions / Widgets; Android FCM / Share Activity).

uniffi::setup_scaffolding!();

pub mod callbacks;
pub mod extension_entry;
pub mod runtime_handle;
pub mod types;
