// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end `ServerDaemon` integration tests for Pillars 2–5 of O-Machine's Extension Ecosystem
//! Foundation (ADR 0028):
//! - Pillar 2: DAG `NeedsDependencies`, event-driven wakeup, runtime fault isolation, reverse-dep
//!   guards (`--force`), cycle rejection, `ext.graph`, and auto-maintained `extensions.lock`.
//! - Pillar 3: Two-layer `PackageId` vs `--as` mount `ExtensionId` and diamond major-version
//!   coexistence.
//! - Pillar 4: Ed25519 trust ring, `ExtensionTrustPolicy::Enforced`, `PermissionDiff` escalation
//!   gate (`approve_permissions` + `expected_manifest_sha256`), cross-`PackageId` hijack block,
//!   and `SemVer` downgrade refusal.
//! - Pillar 5: 4-in-1 cold-state (`bundle/` + `data/` + `StateStore["ext:<id>:*"]` + meta)
//!   auto-rollback, manual `ext.rollback` via `.last-good/`, host `[config]` isolation, and crash
//!   recovery in `ExtensionHost::recover()`.

#![cfg(unix)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use gateway::{ClientConfig, OMachineClient, PairOptions};
use host::extension::{
    pack_extension_bundle_tar_gz, read_manifest_with_sha256_from_tar_gz, sha256_hex,
};
use o_machine_server::{
    DaemonConfig, DaemonStartOptions, ServerDaemon, StartupPairingPolicy, StorageSection,
};
use proto::event::{BlobData, Source};
use proto::extension::trust::{
    bundle_signing_payload, ed25519_public_key_b64, sign_ed25519_payload,
};
use proto::wire::ExtensionRegistration;
use proto::{
    ContractId, ExtensionConfigPatchRequest, ExtensionId, ExtensionInstallRequest,
    ExtensionInstallSource, ExtensionManagement, ExtensionRuntimeState, ExtensionTrustAddRequest,
    ExtensionTrustPolicy, PackageId, SourceId, TrustedKeyRole,
};
use serde_json::json;

use crate::TestResult;

static SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Result<Self, std::io::Error> {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "omachine-server-eco-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct BundleSpec<'a> {
    package: &'a str,
    version: &'a str,
    provides: &'a [&'a str],
    requires: &'a [&'a str],
    extra_toml: &'a str,
    script_body: &'a str,
}

fn build_bundle(
    dir: &Path,
    spec: &BundleSpec<'_>,
) -> Result<(Vec<u8>, String, String), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt as _;

    let _ = fs::remove_dir_all(dir);
    fs::create_dir_all(dir.join("bin"))?;
    let provides = spec
        .provides
        .iter()
        .map(|s| format!("\"{s}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let requires = spec
        .requires
        .iter()
        .map(|s| format!("\"{s}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let manifest = format!(
        r#"schema_version = 2

[extension]
package = "{pkg}"
version = "{ver}"
name = "Test {pkg}"
protocol = "om-ext/1"
api_level = 1

[contracts]
provides = [{provides}]
requires = [{requires}]

{extra}

[runtime]
command = "bin/run.sh"
"#,
        pkg = spec.package,
        ver = spec.version,
        extra = spec.extra_toml,
    );
    fs::write(dir.join("extension.toml"), manifest)?;
    let script_path = dir.join("bin/run.sh");
    fs::write(&script_path, format!("#!/bin/sh\n{}\n", spec.script_body))?;
    fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755))?;
    let (_, archive_bytes) = pack_extension_bundle_tar_gz(dir)?;
    let (_, manifest_sha) = read_manifest_with_sha256_from_tar_gz(&archive_bytes)?;
    let archive_sha = sha256_hex(&archive_bytes);
    Ok((archive_bytes, archive_sha, manifest_sha))
}

async fn start_daemon(
    data_dir: PathBuf,
    storage: StorageSection,
    trust_policy: ExtensionTrustPolicy,
) -> Result<(ServerDaemon, OMachineClient), Box<dyn std::error::Error>> {
    let mut cfg = DaemonConfig::default();
    "127.0.0.1:0".clone_into(&mut cfg.server.bind);
    cfg.storage = storage;
    cfg.extensions.trust_policy = trust_policy;
    let daemon = ServerDaemon::start(DaemonStartOptions {
        data_dir,
        config: cfg,
        startup_pairing: StartupPairingPolicy::Always,
        oracle_override: None,
    })
    .await?;
    let uri = daemon
        .startup_pairing()
        .ok_or("missing startup pairing")?
        .uri
        .clone();
    let admin = OMachineClient::pair_from_uri(&uri, PairOptions::default())
        .await?
        .client;
    Ok((daemon, admin))
}

async fn upload_blob(
    admin: &OMachineClient,
    bytes: Vec<u8>,
) -> Result<proto::BlobId, Box<dyn std::error::Error>> {
    let receipt = admin
        .blobs()
        .upload(BlobData {
            bytes: bytes.into(),
            mime: "application/gzip".to_owned(),
            name: Some("bundle.tar.gz".to_owned()),
        })
        .await?;
    Ok(receipt.id)
}

fn unsigned_blob_req(blob_id: proto::BlobId, manifest_sha: String) -> ExtensionInstallRequest {
    ExtensionInstallRequest {
        source: ExtensionInstallSource::Blob { blob_id },
        id: None,
        expected_manifest_sha256: Some(manifest_sha),
        approve_permissions: false,
        allow_unsigned: true,
        allow_downgrade: false,
        allow_missing_deps: false,
        replace_package: false,
        skip_data_snapshot: false,
        force: false,
        key_id: None,
        signature: None,
        enable: true,
        replace: false,
    }
}

async fn wait_for_state(
    admin: &OMachineClient,
    id: &str,
    want: ExtensionRuntimeState,
) -> Result<Option<u32>, Box<dyn std::error::Error>> {
    wait_for_state_matching(admin, id, want, |_| true).await
}

async fn wait_for_state_matching(
    admin: &OMachineClient,
    id: &str,
    want: ExtensionRuntimeState,
    mut predicate: impl FnMut(Option<u32>) -> bool,
) -> Result<Option<u32>, Box<dyn std::error::Error>> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let detail = admin.extensions().get(id).await?;
        if let ExtensionManagement::Supervised { state, pid, .. } = detail.summary.management
            && state == want
            && predicate(pid)
        {
            return Ok(pid);
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!(
                "timed out waiting for '{id}' to reach {want:?}, last management={:?}",
                detail.summary.management
            )
            .into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

struct AutoExtConnector {
    task: tokio::task::JoinHandle<()>,
}

impl AutoExtConnector {
    fn spawn(handoff_dir: PathBuf, ext_id: &str) -> Result<Self, Box<dyn std::error::Error>> {
        fs::create_dir_all(&handoff_dir)?;
        let reg = ExtensionRegistration::new(Source::new(
            SourceId::new(format!("ext:{ext_id}"))?,
            "extension",
        ));
        let task = tokio::spawn(async move {
            let mut last_token = String::new();
            let mut active_conn = None;
            let token_path = handoff_dir.join("token.txt");
            let endpoint_path = handoff_dir.join("endpoint.txt");
            loop {
                if let (Ok(token), Ok(endpoint)) = (
                    tokio::fs::read_to_string(&token_path).await,
                    tokio::fs::read_to_string(&endpoint_path).await,
                ) && !token.is_empty()
                    && !endpoint.is_empty()
                    && token != last_token
                {
                    drop(active_conn.take());
                    if let Ok(client) = OMachineClient::new(ClientConfig::new(&endpoint, &token))
                        && let Ok(conn) = client.connect_extension(reg.clone()).await
                    {
                        last_token = token;
                        active_conn = Some(conn);
                    }
                }
                tokio::time::sleep(Duration::from_millis(35)).await;
            }
        });
        Ok(Self { task })
    }
}

impl Drop for AutoExtConnector {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn handshake_script(handoff_dir: &Path, extra_before_sleep: &str) -> String {
    let dir = handoff_dir.display();
    format!(
        "trap 'exit 0' TERM INT\n\
         mkdir -p '{dir}'\n\
         {extra_before_sleep}\n\
         printf '%s' \"$OMACHINE_EXT_ENDPOINT\" > '{dir}/endpoint.txt.tmp'\n\
         mv '{dir}/endpoint.txt.tmp' '{dir}/endpoint.txt'\n\
         printf '%s' \"$OMACHINE_EXT_TOKEN\" > '{dir}/token.txt.tmp'\n\
         mv '{dir}/token.txt.tmp' '{dir}/token.txt'\n\
         while true; do sleep 60 >/dev/null 2>&1 & wait $! || true; done"
    )
}

const SLEEP_CTRL_TOML: &str =
    "[permissions]\nupcalls = [\"control\"]\ncontrol_provide = [\"$self\"]";
const SLEEP_SCRIPT: &str = "trap 'exit 0' TERM INT\nsleep 60 >/dev/null 2>&1 & wait $!";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dag_needs_dependencies_event_wakeup_fault_isolation_and_reverse_dep_guards() -> TestResult
{
    let tmp = TempDir::new("dag")?;
    let (daemon, admin) = start_daemon(
        tmp.0.join("daemon"),
        StorageSection::InMemory {},
        ExtensionTrustPolicy::Strict,
    )
    .await?;

    let cons_handoff = tmp.0.join("h-cons");
    let prov_handoff = tmp.0.join("h-prov");
    let c_cons = AutoExtConnector::spawn(cons_handoff.clone(), "consumer")?;
    let c_prov = AutoExtConnector::spawn(prov_handoff.clone(), "provider")?;
    let cons_script = handshake_script(&cons_handoff, "");
    let prov_script = handshake_script(&prov_handoff, "");

    let (cons_bytes, _, cons_sha) = build_bundle(
        &tmp.0.join("cons"),
        &BundleSpec {
            package: "omachine/consumer",
            version: "0.1.0",
            provides: &["consumer@1.0"],
            requires: &["demo-iface@1.0"],
            extra_toml: SLEEP_CTRL_TOML,
            script_body: &cons_script,
        },
    )?;

    // 1. Missing required contract fails closed unless allow_missing_deps=true.
    let b1 = upload_blob(&admin, cons_bytes.clone()).await?;
    assert!(
        admin
            .extensions()
            .install(&unsigned_blob_req(b1, cons_sha.clone()))
            .await
            .is_err()
    );

    let mut req = unsigned_blob_req(upload_blob(&admin, cons_bytes).await?, cons_sha);
    req.allow_missing_deps = true;
    let res = admin.extensions().install(&req).await?;
    assert!(matches!(
        &res.extension.management,
        ExtensionManagement::Supervised {
            state: ExtensionRuntimeState::NeedsDependencies,
            pid: None,
            missing_dependencies,
            ..
        } if missing_dependencies == &vec![ContractId::parse("demo-iface@1.0")?]
    ));

    // 2. Installing provider (demo-iface@1.1 satisfies @1.0) automatically wakes consumer -> Running!
    let (prov_bytes, _, prov_sha) = build_bundle(
        &tmp.0.join("prov"),
        &BundleSpec {
            package: "omachine/provider",
            version: "0.1.0",
            provides: &["demo-iface@1.1"],
            requires: &[],
            extra_toml: SLEEP_CTRL_TOML,
            script_body: &prov_script,
        },
    )?;
    admin
        .extensions()
        .install(&unsigned_blob_req(
            upload_blob(&admin, prov_bytes).await?,
            prov_sha,
        ))
        .await?;
    let consumer_pid_before = wait_for_state(&admin, "consumer", ExtensionRuntimeState::Running)
        .await?
        .ok_or("consumer must have live PID once provider is Running")?;

    // 3. `ext.graph` topo-sorts provider before consumer; `extensions.lock` is auto-maintained.
    let graph = admin.extensions().graph().await?;
    let pos_prov = graph
        .boot_order
        .iter()
        .position(|id| id.as_str() == "provider")
        .ok_or("missing provider")?;
    let pos_cons = graph
        .boot_order
        .iter()
        .position(|id| id.as_str() == "consumer")
        .ok_or("missing consumer")?;
    assert!(pos_prov < pos_cons, "provider must boot before consumer");
    assert!(
        daemon
            .layout()
            .extensions_dir()
            .join(proto::EXTENSION_LOCKFILE_NAME)
            .is_file()
    );
    assert_eq!(admin.extensions().lockfile().await?.extensions.len(), 2);

    // 4. Runtime fault isolation: reloading provider NEVER cascade-kills running consumer!
    verify_provider_reload_fault_isolation(&admin, consumer_pid_before).await?;

    verify_reverse_dep_guards_and_cycles(&tmp.0, &admin).await?;
    drop((c_cons, c_prov));
    daemon.shutdown().await?;
    Ok(())
}

async fn verify_provider_reload_fault_isolation(
    admin: &OMachineClient,
    consumer_pid_before: u32,
) -> TestResult {
    let provider_pid_before = wait_for_state(admin, "provider", ExtensionRuntimeState::Running)
        .await?
        .ok_or("provider must have live PID before reload")?;
    admin.extensions().reload("provider").await?;
    let provider_pid_after =
        wait_for_state_matching(admin, "provider", ExtensionRuntimeState::Running, |pid| {
            pid.is_some_and(|p| p != provider_pid_before)
        })
        .await?
        .ok_or("provider must reach Running with a new PID after reload")?;
    assert_ne!(provider_pid_before, provider_pid_after);
    let consumer_pid_after = wait_for_state(admin, "consumer", ExtensionRuntimeState::Running)
        .await?
        .ok_or("consumer must remain Running after provider reload")?;
    assert_eq!(consumer_pid_before, consumer_pid_after);
    Ok(())
}

async fn verify_reverse_dep_guards_and_cycles(tmp: &Path, admin: &OMachineClient) -> TestResult {
    // Reverse-dep guards block disable, remove, and breaking upgrade without `force: true`.
    assert!(admin.extensions().disable("provider").await.is_err());
    assert!(admin.extensions().remove("provider").await.is_err());
    let (break_bytes, _, break_sha) = build_bundle(
        &tmp.join("prov-break"),
        &BundleSpec {
            package: "omachine/provider",
            version: "0.2.0",
            provides: &["demo-iface@2.0"],
            requires: &[],
            extra_toml: SLEEP_CTRL_TOML,
            script_body: SLEEP_SCRIPT,
        },
    )?;
    let mut break_req = unsigned_blob_req(upload_blob(admin, break_bytes).await?, break_sha);
    break_req.replace = true;
    assert!(admin.extensions().install(&break_req).await.is_err());
    admin
        .extensions()
        .remove_with_force("provider", true)
        .await?;

    // Circular requires are ALWAYS rejected fail-closed (even with force=true & allow_missing_deps=true).
    let (first_bytes, _, first_sha) = build_bundle(
        &tmp.join("cyc-a"),
        &BundleSpec {
            package: "omachine/cyc-a",
            version: "0.1.0",
            provides: &["cyca@1.0"],
            requires: &["cycb@1.0"],
            extra_toml: SLEEP_CTRL_TOML,
            script_body: SLEEP_SCRIPT,
        },
    )?;
    let mut first_req = unsigned_blob_req(upload_blob(admin, first_bytes).await?, first_sha);
    first_req.allow_missing_deps = true;
    admin.extensions().install(&first_req).await?;

    let (second_bytes, _, second_sha) = build_bundle(
        &tmp.join("cyc-b"),
        &BundleSpec {
            package: "omachine/cyc-b",
            version: "0.1.0",
            provides: &["cycb@1.0"],
            requires: &["cyca@1.0"],
            extra_toml: SLEEP_CTRL_TOML,
            script_body: SLEEP_SCRIPT,
        },
    )?;
    let mut second_req = unsigned_blob_req(upload_blob(admin, second_bytes).await?, second_sha);
    second_req.allow_missing_deps = true;
    second_req.force = true;
    assert!(admin.extensions().install(&second_req).await.is_err());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multi_instance_as_and_diamond_major_version_coexistence() -> TestResult {
    let tmp = TempDir::new("diamond")?;
    let (daemon, admin) = start_daemon(
        tmp.0.join("daemon"),
        StorageSection::InMemory {},
        ExtensionTrustPolicy::Strict,
    )
    .await?;

    let h1 = tmp.0.join("h-w1");
    let h2 = tmp.0.join("h-w2");
    let h3 = tmp.0.join("h-acme");
    let c1 = AutoExtConnector::spawn(h1.clone(), "widget-v1")?;
    let c2 = AutoExtConnector::spawn(h2.clone(), "widget-v2")?;
    let c3 = AutoExtConnector::spawn(h3.clone(), "acme-tool")?;
    let s1 = handshake_script(&h1, "");
    let s2 = handshake_script(&h2, "");
    let s3 = handshake_script(&h3, "");

    let (v1_bytes, _, v1_sha) = build_bundle(
        &tmp.0.join("w-v1"),
        &BundleSpec {
            package: "omachine/widget",
            version: "1.0.0",
            provides: &["widget@1.0"],
            requires: &[],
            extra_toml: SLEEP_CTRL_TOML,
            script_body: &s1,
        },
    )?;
    let (v2_bytes, _, v2_sha) = build_bundle(
        &tmp.0.join("w-v2"),
        &BundleSpec {
            package: "omachine/widget",
            version: "2.0.0",
            provides: &["widget@2.0"],
            requires: &[],
            extra_toml: SLEEP_CTRL_TOML,
            script_body: &s2,
        },
    )?;
    let (tp_bytes, _, tp_sha) = build_bundle(
        &tmp.0.join("acme-tool"),
        &BundleSpec {
            package: "acme/tool",
            version: "0.1.0",
            provides: &["acme-tool@1.0"],
            requires: &["widget@1.0", "widget@2.0"],
            extra_toml: SLEEP_CTRL_TOML,
            script_body: &s3,
        },
    )?;

    let mut req1 = unsigned_blob_req(upload_blob(&admin, v1_bytes).await?, v1_sha);
    req1.id = Some(ExtensionId::new("widget-v1")?);
    let r1 = admin.extensions().install(&req1).await?;
    assert_eq!(r1.extension.id.as_str(), "widget-v1");
    assert_eq!(
        r1.extension.package.as_ref().map(PackageId::as_str),
        Some("omachine/widget")
    );
    wait_for_state(&admin, "widget-v1", ExtensionRuntimeState::Running).await?;

    let mut req2 = unsigned_blob_req(upload_blob(&admin, v2_bytes).await?, v2_sha);
    req2.id = Some(ExtensionId::new("widget-v2")?);
    assert_eq!(
        admin
            .extensions()
            .install(&req2)
            .await?
            .extension
            .id
            .as_str(),
        "widget-v2"
    );
    wait_for_state(&admin, "widget-v2", ExtensionRuntimeState::Running).await?;

    // Third-party `acme/tool` defaults to mount ID `acme-tool` and resolves both widget@1.0 & @2.0.
    let r3 = admin
        .extensions()
        .install(&unsigned_blob_req(
            upload_blob(&admin, tp_bytes).await?,
            tp_sha,
        ))
        .await?;
    assert_eq!(r3.extension.id.as_str(), "acme-tool");
    wait_for_state(&admin, "acme-tool", ExtensionRuntimeState::Running).await?;

    let d1 = admin.extensions().get("widget-v1").await?;
    let d2 = admin.extensions().get("widget-v2").await?;
    assert_eq!(
        d1.summary.permissions.control_provide,
        BTreeSet::from(["widget-v1".to_owned()])
    );
    assert_eq!(
        d2.summary.permissions.control_provide,
        BTreeSet::from(["widget-v2".to_owned()])
    );

    drop((c1, c2, c3));
    daemon.shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trust_ring_enforced_policy_permission_diff_hijack_and_downgrade_gates() -> TestResult {
    let tmp = TempDir::new("trust")?;
    let (daemon, admin) = start_daemon(
        tmp.0.join("daemon"),
        StorageSection::InMemory {},
        ExtensionTrustPolicy::Enforced,
    )
    .await?;

    let demo_handoff = tmp.0.join("h-demo");
    let c_demo = AutoExtConnector::spawn(demo_handoff.clone(), "demo")?;
    let demo_script = handshake_script(&demo_handoff, "");

    let seed = [0x77_u8; 32];
    let platform = proto::current_platform_target();
    let (v1_bytes, v1_arc, v1_man) = build_bundle(
        &tmp.0.join("v1"),
        &BundleSpec {
            package: "omachine/demo",
            version: "0.1.0",
            provides: &["demo@1.0"],
            requires: &[],
            extra_toml: SLEEP_CTRL_TOML,
            script_body: &demo_script,
        },
    )?;

    // 1. Fresh host automatically seeds O-Machine's built-in official release verifying key,
    //    and Enforced policy still rejects local unsigned blobs even when allow_unsigned=true.
    let initial_trust = admin.extensions().trust_list().await?;
    assert!(
        initial_trust
            .keys
            .iter()
            .any(|k| k.key_id == proto::OFFICIAL_RELEASE_KEY_ID),
        "fresh daemon should seed built-in official release key"
    );
    let b_unsigned = upload_blob(&admin, v1_bytes.clone()).await?;
    assert!(
        admin
            .extensions()
            .install(&unsigned_blob_req(b_unsigned, v1_man.clone()))
            .await
            .is_err()
    );

    // 2. Register publisher key; tampered sig fails; valid sig succeeds.
    admin
        .extensions()
        .trust_add(&ExtensionTrustAddRequest {
            key_id: "pub-test".to_owned(),
            public_key: ed25519_public_key_b64(&seed),
            publishers: BTreeSet::from(["omachine".to_owned(), "evil".to_owned()]),
            role: TrustedKeyRole::Publisher,
            label: Some("test publisher".to_owned()),
        })
        .await?;
    assert!(
        admin
            .extensions()
            .trust_list()
            .await?
            .keys
            .iter()
            .any(|k| k.key_id == "pub-test")
    );

    let mut bad_sig = signed_blob_req(
        upload_blob(&admin, v1_bytes.clone()).await?,
        v1_man.clone(),
        "pub-test",
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
            .to_owned(),
    );
    bad_sig.replace = false;
    assert!(admin.extensions().install(&bad_sig).await.is_err());

    let sig_v1 = sign_bundle(&seed, "omachine/demo", "0.1.0", &platform, &v1_arc, &v1_man)?;
    admin
        .extensions()
        .install(&signed_blob_req(
            upload_blob(&admin, v1_bytes.clone()).await?,
            v1_man.clone(),
            "pub-test",
            sig_v1.clone(),
        ))
        .await?;

    verify_hijack_downgrade_and_permission_diff(
        &tmp.0,
        &admin,
        &seed,
        &platform,
        &v1_bytes,
        &v1_man,
        &sig_v1,
        &demo_script,
    )
    .await?;
    assert!(admin.extensions().trust_remove("pub-test").await?);
    drop(c_demo);
    assert_official_release_key_removal_persists(daemon, &admin, &tmp.0.join("daemon")).await?;
    Ok(())
}

async fn assert_official_release_key_removal_persists(
    daemon: ServerDaemon,
    admin: &OMachineClient,
    daemon_dir: &Path,
) -> TestResult {
    assert!(
        admin
            .extensions()
            .trust_remove(proto::OFFICIAL_RELEASE_KEY_ID)
            .await?
    );
    daemon.shutdown().await?;

    let (daemon_reloaded, admin_reloaded) = start_daemon(
        daemon_dir.to_path_buf(),
        StorageSection::InMemory {},
        ExtensionTrustPolicy::Enforced,
    )
    .await?;
    let reloaded_trust = admin_reloaded.extensions().trust_list().await?;
    assert!(
        !reloaded_trust
            .keys
            .iter()
            .any(|k| k.key_id == proto::OFFICIAL_RELEASE_KEY_ID),
        "explicitly removed official release key must not be re-seeded after restart"
    );
    daemon_reloaded.shutdown().await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn verify_hijack_downgrade_and_permission_diff(
    tmp: &Path,
    admin: &OMachineClient,
    seed: &[u8; 32],
    platform: &str,
    v1_bytes: &[u8],
    v1_man: &str,
    sig_v1: &str,
    demo_script: &str,
) -> TestResult {
    // 3. Cross-PackageId hijack blocked unless replace_package=true.
    let (evil_bytes, evil_arc, evil_man) = build_bundle(
        &tmp.join("evil"),
        &BundleSpec {
            package: "evil/demo",
            version: "0.2.0",
            provides: &["demo@1.0"],
            requires: &[],
            extra_toml: SLEEP_CTRL_TOML,
            script_body: demo_script,
        },
    )?;
    let mut hijack = signed_blob_req(
        upload_blob(admin, evil_bytes).await?,
        evil_man.clone(),
        "pub-test",
        sign_bundle(seed, "evil/demo", "0.2.0", platform, &evil_arc, &evil_man)?,
    );
    hijack.id = Some(ExtensionId::new("demo")?);
    hijack.replace = true;
    assert!(admin.extensions().install(&hijack).await.is_err());

    // 4. Same-permission patch succeeds; SemVer downgrade refused unless allow_downgrade=true.
    let (v2_bytes, v2_arc, v2_man) = build_bundle(
        &tmp.join("v2"),
        &BundleSpec {
            package: "omachine/demo",
            version: "0.2.0",
            provides: &["demo@1.0"],
            requires: &[],
            extra_toml: SLEEP_CTRL_TOML,
            script_body: demo_script,
        },
    )?;
    let mut ok_v2 = signed_blob_req(
        upload_blob(admin, v2_bytes).await?,
        v2_man.clone(),
        "pub-test",
        sign_bundle(seed, "omachine/demo", "0.2.0", platform, &v2_arc, &v2_man)?,
    );
    ok_v2.replace = true;
    admin.extensions().install(&ok_v2).await?;

    let mut dg_refused = signed_blob_req(
        upload_blob(admin, v1_bytes.to_vec()).await?,
        v1_man.to_owned(),
        "pub-test",
        sig_v1.to_owned(),
    );
    dg_refused.replace = true;
    assert!(admin.extensions().install(&dg_refused).await.is_err());

    let mut dg_ok = signed_blob_req(
        upload_blob(admin, v1_bytes.to_vec()).await?,
        v1_man.to_owned(),
        "pub-test",
        sig_v1.to_owned(),
    );
    dg_ok.replace = true;
    dg_ok.allow_downgrade = true;
    admin.extensions().install(&dg_ok).await?;

    // 5. Permission escalation requires approve_permissions=true AND exact expected_manifest_sha256.
    let (v3_bytes, v3_arc, v3_man) = build_bundle(
        &tmp.join("v3"),
        &BundleSpec {
            package: "omachine/demo",
            version: "0.3.0",
            provides: &["demo@1.0"],
            requires: &[],
            extra_toml: "[permissions]\nupcalls = [\"control\"]\ncontrol_provide = [\"$self\"]\ncontrol_call_interfaces = [\"memory@1\"]\nsyscalls = [\"secrets\"]",
            script_body: demo_script,
        },
    )?;
    let sig_v3 = sign_bundle(seed, "omachine/demo", "0.3.0", platform, &v3_arc, &v3_man)?;

    let mut no_approve = signed_blob_req(
        upload_blob(admin, v3_bytes.clone()).await?,
        v3_man.clone(),
        "pub-test",
        sig_v3.clone(),
    );
    no_approve.replace = true;
    assert!(admin.extensions().install(&no_approve).await.is_err());

    let mut wrong_sha = signed_blob_req(
        upload_blob(admin, v3_bytes.clone()).await?,
        "0".repeat(64),
        "pub-test",
        sig_v3.clone(),
    );
    wrong_sha.replace = true;
    wrong_sha.approve_permissions = true;
    assert!(admin.extensions().install(&wrong_sha).await.is_err());

    let mut approved = signed_blob_req(
        upload_blob(admin, v3_bytes).await?,
        v3_man,
        "pub-test",
        sig_v3,
    );
    approved.replace = true;
    approved.approve_permissions = true;
    admin.extensions().install(&approved).await?;
    Ok(())
}

fn sign_bundle(
    seed: &[u8; 32],
    pkg: &str,
    ver: &str,
    platform: &str,
    arc_sha: &str,
    man_sha: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    let payload = bundle_signing_payload(&PackageId::new(pkg)?, ver, platform, arc_sha, man_sha);
    Ok(sign_ed25519_payload(seed, &payload))
}

fn signed_blob_req(
    blob_id: proto::BlobId,
    manifest_sha: String,
    key_id: &str,
    signature: String,
) -> ExtensionInstallRequest {
    let mut req = unsigned_blob_req(blob_id, manifest_sha);
    req.allow_unsigned = false;
    req.key_id = Some(key_id.to_owned());
    req.signature = Some(signature);
    req
}

const VAULT_DEMO_CFG_TOML: &str = r#"[permissions]
upcalls = ["control"]
control_provide = ["$self"]
syscalls = ["storage"]

[config]
schema_version = 1
reload = "hot"

[[config.fields]]
key = "api_key"
title = "API Key"
type = "string"
secret = true
required = false
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn four_in_one_cold_state_auto_rollback_manual_rollback_and_crash_recovery() -> TestResult {
    let tmp = TempDir::new("rollback4")?;
    let daemon_dir = tmp.0.join("daemon");
    let (daemon, admin) = start_daemon(
        daemon_dir.clone(),
        StorageSection::default(),
        ExtensionTrustPolicy::Strict,
    )
    .await?;

    let vd_handoff = tmp.0.join("h-vault");
    let c_vd = AutoExtConnector::spawn(vd_handoff.clone(), "vault-demo")?;
    let v1_script = handshake_script(&vd_handoff, "");

    // 1. Install v0.1.0 + seed private `data/marker.txt`, `StateStore["ext:vault-demo:schema"]`, and host `[config]`.
    let (v1_bytes, _, v1_sha) = build_bundle(
        &tmp.0.join("r-v1"),
        &BundleSpec {
            package: "omachine/vault-demo",
            version: "0.1.0",
            provides: &["vault-demo@1.0"],
            requires: &[],
            extra_toml: VAULT_DEMO_CFG_TOML,
            script_body: &v1_script,
        },
    )?;
    admin
        .extensions()
        .install(&unsigned_blob_req(
            upload_blob(&admin, v1_bytes).await?,
            v1_sha,
        ))
        .await?;
    wait_for_state(&admin, "vault-demo", ExtensionRuntimeState::Running).await?;

    let ext_dir = daemon.layout().extensions_dir().join("vault-demo");
    let marker = ext_dir.join("data/marker.txt");
    fs::write(&marker, "v1-data")?;
    admin
        .state()
        .set("ext:vault-demo:schema", json!({ "ver": 1 }))
        .await?;
    admin
        .extensions()
        .config_patch(&ExtensionConfigPatchRequest {
            id: ExtensionId::new("vault-demo")?,
            set: BTreeMap::from([("api_key".to_owned(), json!("host-secret-survives"))]),
            unset: BTreeSet::new(),
        })
        .await?;

    // 2. Failing v0.2.0 mutates `data/marker.txt` then exits 1 -> auto-rollback restores all 4 + keeps host config!
    let (bad_bytes, _, bad_sha) = build_bundle(
        &tmp.0.join("r-bad"),
        &BundleSpec {
            package: "omachine/vault-demo",
            version: "0.2.0",
            provides: &["vault-demo@1.0"],
            requires: &[],
            extra_toml: VAULT_DEMO_CFG_TOML,
            script_body: "printf 'v2-corrupted' > \"$OMACHINE_EXT_DATA_DIR/marker.txt\"\nexit 1",
        },
    )?;
    let mut bad_req = unsigned_blob_req(upload_blob(&admin, bad_bytes).await?, bad_sha);
    bad_req.replace = true;
    assert!(admin.extensions().install(&bad_req).await.is_err());
    assert_eq!(fs::read_to_string(&marker)?, "v1-data");
    assert_eq!(
        admin.state().get("ext:vault-demo:schema").await?,
        Some(json!({ "ver": 1 }))
    );
    assert!(
        admin
            .extensions()
            .config_get("vault-demo")
            .await?
            .secrets
            .get("api_key")
            .is_some_and(|s| s.is_set)
    );

    // 3. Healthy v0.2.0 mutates data + state -> `.last-good/` promoted -> manual `ext.rollback` restores v0.1.0!
    verify_manual_rollback_and_crash_recovery(
        &tmp.0,
        &vd_handoff,
        c_vd,
        daemon,
        &admin,
        daemon_dir,
        &ext_dir,
        &marker,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn verify_manual_rollback_and_crash_recovery(
    tmp: &Path,
    vd_handoff: &Path,
    c_vd: AutoExtConnector,
    daemon: ServerDaemon,
    admin: &OMachineClient,
    daemon_dir: PathBuf,
    ext_dir: &Path,
    marker: &Path,
) -> TestResult {
    let v2_script = handshake_script(
        vd_handoff,
        "printf 'v2-live' > \"$OMACHINE_EXT_DATA_DIR/marker.txt\"",
    );
    let (v2_bytes, _, v2_sha) = build_bundle(
        &tmp.join("r-v2"),
        &BundleSpec {
            package: "omachine/vault-demo",
            version: "0.2.0",
            provides: &["vault-demo@1.0"],
            requires: &[],
            extra_toml: VAULT_DEMO_CFG_TOML,
            script_body: &v2_script,
        },
    )?;
    let mut v2_req = unsigned_blob_req(upload_blob(admin, v2_bytes).await?, v2_sha);
    v2_req.replace = true;
    admin.extensions().install(&v2_req).await?;
    admin
        .state()
        .set("ext:vault-demo:schema", json!({ "ver": 2 }))
        .await?;

    let d_v2 = admin.extensions().get("vault-demo").await?;
    assert_eq!(d_v2.summary.version.as_deref(), Some("0.2.0"));
    assert!(matches!(
        d_v2.summary.management,
        ExtensionManagement::Supervised {
            rollback_available: true,
            ..
        }
    ));
    assert_eq!(fs::read_to_string(marker)?, "v2-live");

    let rb = admin.extensions().rollback("vault-demo", false).await?;
    assert_eq!(rb.previous_version, "0.2.0");
    assert_eq!(rb.restored_version, "0.1.0");
    assert!(rb.restored_data);
    assert_eq!(rb.restored_state_keys, 1);
    assert_eq!(fs::read_to_string(marker)?, "v1-data");
    assert_eq!(
        admin.state().get("ext:vault-demo:schema").await?,
        Some(json!({ "ver": 1 }))
    );
    assert!(
        admin
            .extensions()
            .config_get("vault-demo")
            .await?
            .secrets
            .get("api_key")
            .is_some_and(|s| s.is_set)
    );

    // 4. Simulate unclean crash mid-upgrade (`.rollback-999/` with phase="pending") and verify `recover()`!
    admin
        .state()
        .set("ext:vault-demo:schema", json!({ "ver": 99 }))
        .await?;
    drop(c_vd);
    daemon.shutdown().await?;
    plant_pending_crash_snapshot(ext_dir)?;

    let (daemon2, admin2) = start_daemon(
        daemon_dir,
        StorageSection::default(),
        ExtensionTrustPolicy::Strict,
    )
    .await?;
    assert_eq!(fs::read_to_string(marker)?, "pre-crash-v1");
    assert_eq!(
        admin2.state().get("ext:vault-demo:schema").await?,
        Some(json!({ "ver": 77 }))
    );
    assert!(!ext_dir.join(".rollback-999").exists());
    daemon2.shutdown().await?;
    Ok(())
}

fn plant_pending_crash_snapshot(ext_dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let snap = ext_dir.join(".rollback-999");
    fs::create_dir_all(snap.join("bundle/bin"))?;
    fs::create_dir_all(snap.join("data"))?;
    fs::copy(
        ext_dir.join("bundle/extension.toml"),
        snap.join("bundle/extension.toml"),
    )?;
    fs::copy(
        ext_dir.join("bundle/bin/run.sh"),
        snap.join("bundle/bin/run.sh"),
    )?;
    fs::copy(ext_dir.join("extension.toml"), snap.join("extension.toml"))?;
    fs::copy(ext_dir.join("state.json"), snap.join("state.json"))?;
    fs::write(snap.join("data/marker.txt"), "pre-crash-v1")?;
    fs::write(ext_dir.join("data/marker.txt"), "half-migrated-v2")?;
    fs::write(
        snap.join("state_store.json"),
        serde_json::to_string(&vec![("ext:vault-demo:schema", json!({ "ver": 77 }))])?,
    )?;
    fs::write(
        snap.join("snapshot.json"),
        serde_json::to_string(&json!({
            "phase": "pending",
            "from_package": "omachine/vault-demo",
            "from_version": "0.1.0",
            "to_version": "0.9.0",
            "created_at_ms": 1_700_000_000_000_i64,
            "data_included": true,
            "data_bytes": 12_u64,
            "state_keys_count": 1_usize
        }))?,
    )?;
    Ok(())
}
