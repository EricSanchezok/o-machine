// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Android's HTTPS verifier needs the application class loader before any client opens.
//! See the initialization contract in rustls-platform-verifier 0.7.1's Android module.

use jni::{
    EnvUnowned,
    errors::ThrowRuntimeExAndDefault,
    jni_mangle, jni_str,
    objects::{JClass, JObject},
};
use o_machine_roamie_core::runtime::{RuntimeError, RuntimeResult};
use std::sync::atomic::{AtomicBool, Ordering};

static INITIALIZED: AtomicBool = AtomicBool::new(false);

/// Called by the native host once per process with the application context.
#[jni_mangle("dev.omachine.roamie.bridge.RoamieAndroid")]
pub fn initialize_tls<'caller>(
    mut caller: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    application: JObject<'caller>,
) {
    caller
        .with_env(|env| -> jni::errors::Result<()> {
            env.find_class(jni_str!("org/rustls/platformverifier/CertificateVerifier"))?;
            rustls_platform_verifier::android::init_with_env(env, application)?;
            INITIALIZED.store(true, Ordering::Release);
            Ok(())
        })
        .resolve::<ThrowRuntimeExAndDefault>();
}

pub(crate) fn require_initialized() -> RuntimeResult<()> {
    if INITIALIZED.load(Ordering::Acquire) {
        Ok(())
    } else {
        Err(RuntimeError::RuntimeUnavailable)
    }
}
