// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::BTreeSet;
use std::fs;

use o_machine_homie_core::HomieError;
use o_machine_homie_core::runtime::{
    WORKSPACE_SIDECAR_BINARY, build_workspace_permissions, derive_workspace_extension_id,
    resolve_workspace_binary,
};
use proto::hook::HookPoint;
use proto::permissions::{SyscallScope, UpcallKind};
use tempfile::TempDir;

use crate::TestResult;

#[test]
fn workspace_extension_id_derivation_is_valid_and_deterministic() -> TestResult {
    let id_a = derive_workspace_extension_id("Eric's MacBook Pro 16")?;
    assert!(id_a.as_str().starts_with("ws-homie-"));
    assert!(id_a.as_str().len() <= 30);
    assert_eq!(
        id_a,
        derive_workspace_extension_id("Eric's MacBook Pro 16")?
    );

    let fallback = derive_workspace_extension_id("!!!")?;
    assert_eq!(fallback.as_str(), "ws-homie-local");
    Ok(())
}

#[test]
fn workspace_permissions_match_least_privilege_manifest() -> TestResult {
    let ext_id = derive_workspace_extension_id("mac-studio")?;
    let perms = build_workspace_permissions(&ext_id);

    assert_eq!(perms.extension_id, ext_id);
    assert_eq!(
        perms.upcalls,
        BTreeSet::from([
            UpcallKind::Capability,
            UpcallKind::Hook,
            UpcallKind::Control,
            UpcallKind::Signal,
        ])
    );
    assert_eq!(perms.hook_points, BTreeSet::from([HookPoint::BeforeInfer]));
    assert_eq!(
        perms.control_provide,
        BTreeSet::from([ext_id.as_str().to_owned()])
    );
    assert_eq!(
        perms.signal_emit,
        BTreeSet::from([ext_id.as_str().to_owned()])
    );
    assert_eq!(
        perms.syscalls,
        BTreeSet::from([
            SyscallScope::Storage,
            SyscallScope::Skills,
            SyscallScope::CapabilityInvoke,
        ])
    );
    assert!(!perms.allows_signal_transcript());
    Ok(())
}

#[test]
fn workspace_binary_resolution_prefers_override_then_sibling_then_errors_honestly() -> TestResult {
    let dir = TempDir::new()?;
    let missing = resolve_workspace_binary(None, Some(dir.path()));
    assert!(matches!(
        missing,
        Err(HomieError::WorkspaceBinaryMissing(_))
    ));

    let sibling = dir.path().join(WORKSPACE_SIDECAR_BINARY);
    fs::write(&sibling, b"stub")?;
    let resolved_sibling = resolve_workspace_binary(None, Some(dir.path()))?;
    assert_eq!(resolved_sibling, sibling);

    let custom = dir.path().join("custom-ws-bin");
    fs::write(&custom, b"override")?;
    let resolved_override = resolve_workspace_binary(Some(&custom), Some(dir.path()))?;
    assert_eq!(resolved_override, custom);

    let bad_override = dir.path().join("does-not-exist");
    assert!(matches!(
        resolve_workspace_binary(Some(&bad_override), Some(dir.path())),
        Err(HomieError::WorkspaceBinaryMissing(_))
    ));
    Ok(())
}
