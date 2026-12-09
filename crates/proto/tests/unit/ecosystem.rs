// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for pre-v1.0 extension ecosystem contracts: `PackageId`, `SemVer`,
//! `ContractVersion` / `InterfaceContract` / `SignalContract` / `ContractId`, `InterfaceFilter`,
//! `$self` template resolution, `control_call_interfaces` validation, `ExtensionDependencyGraph`,
//! `ExtensionTrustStore` / Ed25519 verification, and `ExtensionLockfile`.

use std::cmp::Ordering;
use std::collections::BTreeSet;

#[cfg(feature = "verify")]
use proto::extension::trust::{
    BundleSignatureClaim, RegistryEnvelopeClaim, ed25519_public_key_b64, sign_ed25519_payload,
    verify_trusted_bundle_signature, verify_trusted_cli_signature,
    verify_trusted_registry_envelope,
};
use proto::extension::trust::{
    ExtensionTrustPolicy, ExtensionTrustStore, OFFICIAL_RELEASE_KEY_ID,
    OFFICIAL_RELEASE_PUBLIC_KEY, TrustedKeyRecord, TrustedKeyRole, bundle_signing_payload,
    canonical_json_bytes, cli_signing_payload, registry_signing_payload,
};
use proto::{
    ContractId, ContractVersion, ExtensionDependencyGraph, ExtensionDependencyNode, ExtensionId,
    ExtensionLockfile, InterfaceContract, InterfaceFilter, LockedExtensionEntry, PackageId, SemVer,
    SignalContract, compare_semver, is_valid_control_call_interface_pattern,
    is_valid_self_namespace_template, parse_control_call_interface_pattern,
    resolve_self_namespace_template,
};
use serde_json::json;

use crate::TestResult;

#[test]
fn package_id_validation_and_default_mount_id_derivation() -> TestResult {
    let official = PackageId::new("omachine/realtime")?;
    assert!(official.is_official());
    assert_eq!(official.publisher(), "omachine");
    assert_eq!(official.name(), "realtime");
    assert_eq!(official.default_extension_id()?.as_str(), "realtime");

    let shorthand = PackageId::parse_or_official_shorthand("workspace")?;
    assert_eq!(shorthand, PackageId::new("omachine/workspace")?);

    let third_party = PackageId::new("acme/slack-bridge")?;
    assert!(!third_party.is_official());
    assert_eq!(
        third_party.default_extension_id()?.as_str(),
        "acme-slack-bridge"
    );

    // >30 combined characters forces explicit `--as <id>`.
    let long_pkg = PackageId::new("verylongpublishername/slack-bridge-pro")?;
    assert!(long_pkg.default_extension_id().is_err());

    // Reject reserved package names, double hyphens, nested slashes, uppercase.
    for bad in [
        "",
        "realtime",
        "omachine/ext",
        "omachine/a/b",
        "Acme/slack",
        "bad--pub/slack",
        "pub/bad--name",
    ] {
        assert!(PackageId::new(bad).is_err(), "expected invalid: {bad}");
    }
    Ok(())
}

#[test]
fn semver_and_versioned_contract_satisfaction_and_interface_filters() -> TestResult {
    assert_eq!(
        compare_semver("1.0.0-alpha.1", "1.0.0-alpha.2"),
        Ordering::Less
    );
    assert_eq!(compare_semver("1.0.0-rc.1", "1.0.0"), Ordering::Less);
    assert_eq!(compare_semver("1.2.0", "1.10.0"), Ordering::Less);
    assert_eq!(
        SemVer::parse("1.2.3+build.9")?,
        SemVer::parse("1.2.3+build.9")?
    );
    assert!(SemVer::parse("01.2.3").is_err());

    let p12 = InterfaceContract::parse("realtime@1.2")?;
    let r10 = InterfaceContract::parse("realtime@1.0")?;
    let r13 = InterfaceContract::parse("realtime@1.3")?;
    let r20 = InterfaceContract::parse("realtime@2.0")?;
    assert!(p12.satisfies(&r10));
    assert!(!p12.satisfies(&r13));
    assert!(!p12.satisfies(&r20));
    assert_eq!(p12.to_string(), "realtime@1.2");

    let sig_p = SignalContract::parse("signal:realtime.session@1.4")?;
    let sig_r = SignalContract::parse("signal:realtime.session@1.0")?;
    assert!(sig_p.satisfies(&sig_r));
    assert!(!sig_r.satisfies(&sig_p));

    let c_iface: ContractId = serde_json::from_value(json!("memory@2.1"))?;
    let c_sig: ContractId = serde_json::from_value(json!("signal:todo.list@1.0"))?;
    assert_eq!(serde_json::to_value(&c_iface)?, json!("memory@2.1"));
    assert_eq!(serde_json::to_value(&c_sig)?, json!("signal:todo.list@1.0"));
    assert!(!c_iface.satisfies(&c_sig));

    assert!(InterfaceFilter::parse("realtime")?.matches(&p12));
    assert!(InterfaceFilter::parse("realtime@1")?.matches(&p12));
    assert!(!InterfaceFilter::parse("realtime@2")?.matches(&p12));
    assert!(InterfaceFilter::parse("realtime@1.1")?.matches(&p12));
    assert!(!InterfaceFilter::parse("realtime@1.3")?.matches(&p12));
    assert_eq!(ContractVersion::new(1, 2).to_string(), "1.2");
    Ok(())
}

#[test]
fn self_namespace_templates_and_control_call_interface_patterns() -> TestResult {
    let gpu = ExtensionId::new("workspace-gpu")?;
    assert!(is_valid_self_namespace_template("$self"));
    assert!(is_valid_self_namespace_template("$self-admin"));
    assert!(!is_valid_self_namespace_template("workspace"));
    assert!(!is_valid_self_namespace_template("$self-"));
    assert!(!is_valid_self_namespace_template("$self--bad"));

    assert_eq!(
        resolve_self_namespace_template("$self", &gpu)?,
        "workspace-gpu"
    );
    assert_eq!(
        resolve_self_namespace_template("$self-admin", &gpu)?,
        "workspace-gpu-admin"
    );
    // Rejects resolved namespace exceeding 30 chars.
    let long_id = ExtensionId::new("abcdefghijklmnopqrstuvwx")?;
    assert!(resolve_self_namespace_template("$self-toolong", &long_id).is_err());

    assert_eq!(
        parse_control_call_interface_pattern("realtime@1")?,
        ("realtime", 1, None)
    );
    assert_eq!(
        parse_control_call_interface_pattern("memory@2.search")?,
        ("memory", 2, Some("search"))
    );
    for bad in [
        "realtime",
        "realtime@1.0",
        "realtime@01",
        "ext@1",
        "bad--x@1",
    ] {
        assert!(
            !is_valid_control_call_interface_pattern(bad),
            "expected invalid pattern: {bad}"
        );
    }
    Ok(())
}

#[test]
fn dependency_graph_topo_sort_diamond_coexistence_cycles_and_reverse_deps() -> TestResult {
    let rt_v1 = ExtensionId::new("realtime-v1")?;
    let rt_v2 = ExtensionId::new("realtime-v2")?;
    let voice_a = ExtensionId::new("voice-a")?;
    let voice_b = ExtensionId::new("voice-b")?;

    let c_v1 = ContractId::parse("realtime@1.2")?;
    let c_v2 = ContractId::parse("realtime@2.0")?;
    let req_v1 = ContractId::parse("realtime@1.0")?;
    let req_v2 = ContractId::parse("realtime@2.0")?;

    let graph = ExtensionDependencyGraph::build([
        ExtensionDependencyNode {
            id: rt_v1.clone(),
            package: Some(PackageId::new("omachine/realtime")?),
            enabled: true,
            running: true,
            provides: BTreeSet::from([c_v1.clone()]),
            requires: BTreeSet::new(),
            optional: BTreeSet::new(),
        },
        ExtensionDependencyNode {
            id: rt_v2.clone(),
            package: Some(PackageId::new("omachine/realtime")?),
            enabled: true,
            running: false,
            provides: BTreeSet::from([c_v2]),
            requires: BTreeSet::new(),
            optional: BTreeSet::new(),
        },
        ExtensionDependencyNode {
            id: voice_a.clone(),
            package: Some(PackageId::new("acme/voice-a")?),
            enabled: true,
            running: false,
            provides: BTreeSet::new(),
            requires: BTreeSet::from([req_v1.clone()]),
            optional: BTreeSet::new(),
        },
        ExtensionDependencyNode {
            id: voice_b.clone(),
            package: Some(PackageId::new("acme/voice-b")?),
            enabled: true,
            running: false,
            provides: BTreeSet::new(),
            requires: BTreeSet::from([req_v2.clone()]),
            optional: BTreeSet::new(),
        },
    ]);

    assert!(graph.detect_cycle().is_none());
    let order = graph
        .topological_order()
        .map_err(|c| format!("unexpected cycle: {c:?}"))?;
    let pos = |id: &ExtensionId| order.iter().position(|x| x == id).unwrap_or(usize::MAX);
    assert!(pos(&rt_v1) < pos(&voice_a));
    assert!(pos(&rt_v2) < pos(&voice_b));

    // Running vs static satisfaction: rt_v1 is running, rt_v2 is still starting.
    assert_eq!(graph.unsatisfied_requires(&voice_a, true), Vec::new());
    assert_eq!(graph.unsatisfied_requires(&voice_b, true), vec![req_v2]);
    assert_eq!(graph.unsatisfied_requires(&voice_b, false), Vec::new());

    // Removing rt_v1 breaks voice_a; dropping major v1 on upgrade also breaks voice_a.
    let broken = graph.reverse_dependents_if_removed(&rt_v1);
    assert_eq!(broken, vec![(voice_a.clone(), vec![req_v1])]);

    // Cycle detection returns exact deterministic closed loop.
    let ext_x = ExtensionId::new("ext-x")?;
    let ext_y = ExtensionId::new("ext-y")?;
    let cx = ContractId::parse("iface-x@1.0")?;
    let cy = ContractId::parse("iface-y@1.0")?;
    let cyclic = ExtensionDependencyGraph::build([
        ExtensionDependencyNode {
            id: ext_x.clone(),
            package: None,
            enabled: true,
            running: false,
            provides: BTreeSet::from([cx.clone()]),
            requires: BTreeSet::from([cy.clone()]),
            optional: BTreeSet::new(),
        },
        ExtensionDependencyNode {
            id: ext_y.clone(),
            package: None,
            enabled: true,
            running: false,
            provides: BTreeSet::from([cy]),
            requires: BTreeSet::from([cx]),
            optional: BTreeSet::new(),
        },
    ]);
    let cycle = cyclic.detect_cycle().ok_or("expected cycle")?;
    assert_eq!(cycle, vec![ext_x.clone(), ext_y, ext_x]);
    Ok(())
}

#[test]
fn canonical_json_trust_policy_and_lockfile_validation() -> TestResult {
    let a = canonical_json_bytes(&json!({"b": 1, "a": {"z": true, "m": [2, 1]}}));
    let b = canonical_json_bytes(&json!({"a": {"m": [2, 1], "z": true}, "b": 1}));
    assert_eq!(a, b);
    assert_eq!(
        std::str::from_utf8(&a)?,
        r#"{"a":{"m":[2,1],"z":true},"b":1}"#
    );

    assert_eq!(
        ExtensionTrustPolicy::parse("strict")?,
        ExtensionTrustPolicy::Strict
    );
    assert_eq!(
        ExtensionTrustPolicy::parse("ENFORCED")?,
        ExtensionTrustPolicy::Enforced
    );
    assert!(ExtensionTrustPolicy::parse("off").is_err());

    let lock = ExtensionLockfile {
        schema_version: 1,
        generated_at_ms: 1_700_000_000_000,
        api_level: 1,
        platform: "macos-aarch64".to_owned(),
        extensions: vec![LockedExtensionEntry {
            id: ExtensionId::new("realtime")?,
            package: PackageId::new("omachine/realtime")?,
            version: "0.1.0".to_owned(),
            enabled: true,
            platform: "macos-aarch64".to_owned(),
            source_url: None,
            archive_sha256: Some("a".repeat(64)),
            manifest_sha256: "b".repeat(64),
            key_id: None,
            signature: None,
            provides: BTreeSet::from([ContractId::parse("realtime@1.0")?]),
            requires: BTreeSet::new(),
            optional: BTreeSet::new(),
        }],
    };
    lock.validate()?;
    Ok(())
}

#[cfg(feature = "verify")]
#[test]
fn ed25519_trust_ring_verifies_bundles_and_companion_clis() -> TestResult {
    let pub_secret = [11_u8; 32];
    let pub_pk = ed25519_public_key_b64(&pub_secret);
    let mut trust = ExtensionTrustStore::default();
    trust.upsert_key(TrustedKeyRecord {
        key_id: "omachine-pub-1".to_owned(),
        public_key: pub_pk,
        publishers: BTreeSet::from(["omachine".to_owned()]),
        role: TrustedKeyRole::Publisher,
        added_at_ms: 1_000,
        label: Some("Official".to_owned()),
    })?;
    trust.validate()?;

    let pkg = PackageId::new("omachine/realtime")?;
    let archive_sha = "a".repeat(64);
    let manifest_sha = "b".repeat(64);
    let bundle_sig = sign_ed25519_payload(
        &pub_secret,
        &bundle_signing_payload(&pkg, "0.1.0", "linux-x86_64", &archive_sha, &manifest_sha),
    );
    verify_trusted_bundle_signature(
        &trust,
        &BundleSignatureClaim {
            package: &pkg,
            version: "0.1.0",
            platform: "linux-x86_64",
            archive_sha256: &archive_sha,
            manifest_sha256: &manifest_sha,
            key_id: "omachine-pub-1",
            signature: &bundle_sig,
        },
    )?;

    // Cross-publisher substitution must fail even with a valid key.
    let rogue_pkg = PackageId::new("evil/realtime")?;
    let rogue_sig = sign_ed25519_payload(
        &pub_secret,
        &bundle_signing_payload(
            &rogue_pkg,
            "0.1.0",
            "linux-x86_64",
            &archive_sha,
            &manifest_sha,
        ),
    );
    assert!(
        verify_trusted_bundle_signature(
            &trust,
            &BundleSignatureClaim {
                package: &rogue_pkg,
                version: "0.1.0",
                platform: "linux-x86_64",
                archive_sha256: &archive_sha,
                manifest_sha256: &manifest_sha,
                key_id: "omachine-pub-1",
                signature: &rogue_sig,
            },
        )
        .is_err()
    );

    let cli_sha = "c".repeat(64);
    let cli_sig = sign_ed25519_payload(
        &pub_secret,
        &cli_signing_payload(&pkg, "0.1.0", "macos-aarch64", &cli_sha),
    );
    verify_trusted_cli_signature(
        &trust,
        &pkg,
        "0.1.0",
        "macos-aarch64",
        &cli_sha,
        "omachine-pub-1",
        &cli_sig,
    )?;
    Ok(())
}

#[cfg(feature = "verify")]
#[test]
fn ed25519_registry_envelope_enforces_anti_rollback_expiry_and_role() -> TestResult {
    let pub_secret = [11_u8; 32];
    let reg_secret = [22_u8; 32];
    let mut trust = ExtensionTrustStore::default();
    trust.upsert_key(TrustedKeyRecord {
        key_id: "omachine-pub-1".to_owned(),
        public_key: ed25519_public_key_b64(&pub_secret),
        publishers: BTreeSet::from(["omachine".to_owned()]),
        role: TrustedKeyRole::Publisher,
        added_at_ms: 1_000,
        label: None,
    })?;
    trust.upsert_key(TrustedKeyRecord {
        key_id: "omachine-reg-1".to_owned(),
        public_key: ed25519_public_key_b64(&reg_secret),
        publishers: BTreeSet::new(),
        role: TrustedKeyRole::Registry,
        added_at_ms: 1_000,
        label: None,
    })?;

    let unsigned_index = json!({
        "schema_version": 2,
        "sequence": 5,
        "expires_at_ms": 2_000_000,
        "key_id": "omachine-reg-1",
        "extensions": []
    });
    let reg_sig = sign_ed25519_payload(&reg_secret, &registry_signing_payload(&unsigned_index));
    verify_trusted_registry_envelope(
        &trust,
        &RegistryEnvelopeClaim {
            unsigned_index: &unsigned_index,
            sequence: 5,
            expires_at_ms: 2_000_000,
            now_ms: 1_500_000,
            min_sequence: 4,
            key_id: "omachine-reg-1",
            signature: &reg_sig,
        },
    )?;
    assert!(
        verify_trusted_registry_envelope(
            &trust,
            &RegistryEnvelopeClaim {
                unsigned_index: &unsigned_index,
                sequence: 5,
                expires_at_ms: 2_000_000,
                now_ms: 1_500_000,
                min_sequence: 6,
                key_id: "omachine-reg-1",
                signature: &reg_sig,
            },
        )
        .is_err()
    );
    assert!(
        verify_trusted_registry_envelope(
            &trust,
            &RegistryEnvelopeClaim {
                unsigned_index: &unsigned_index,
                sequence: 5,
                expires_at_ms: 2_000_000,
                now_ms: 2_500_000,
                min_sequence: 4,
                key_id: "omachine-reg-1",
                signature: &reg_sig,
            },
        )
        .is_err()
    );
    let wrong_role_sig =
        sign_ed25519_payload(&pub_secret, &registry_signing_payload(&unsigned_index));
    assert!(
        verify_trusted_registry_envelope(
            &trust,
            &RegistryEnvelopeClaim {
                unsigned_index: &unsigned_index,
                sequence: 5,
                expires_at_ms: 2_000_000,
                now_ms: 1_500_000,
                min_sequence: 4,
                key_id: "omachine-pub-1",
                signature: &wrong_role_sig,
            },
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn official_release_trust_store_validates_and_authorizes_official_publisher() -> TestResult {
    let store = ExtensionTrustStore::with_official_release_key();
    store.validate()?;
    let key = store
        .find_key(OFFICIAL_RELEASE_KEY_ID)
        .ok_or("missing official release key")?;
    assert_eq!(key.public_key, OFFICIAL_RELEASE_PUBLIC_KEY);
    assert_eq!(key.role, TrustedKeyRole::Registry);
    assert!(key.publishers.contains("omachine"));
    assert_eq!(key.publishers.len(), 1);
    Ok(())
}
