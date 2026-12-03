// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use o_machine_server::cli::init::{InitParams, execute_init};
use o_machine_server::cli::ui::render_terminal_qr;
use o_machine_server::{
    DaemonConfig, IDENTITY_PROFILE_FILE, Keystore, LogFormat, ServerLayout, StorageSection,
    WORKSPACE_DIR_NAME,
};
use proto::identity::{FieldPatch, IdentityProfilePatch};

use crate::TestResult;

static COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "o-machine-server-unit-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn terminal_qr_renders_non_empty_unicode_matrix() -> TestResult {
    let qr = render_terminal_qr("om://pair?v=1&data=example-payload")?;
    assert!(!qr.trim().is_empty());
    assert!(qr.lines().count() >= 10);
    Ok(())
}

#[test]
fn keystore_load_public_rejects_tampered_profile_and_offline_update_resigns() -> TestResult {
    let tmp = TempDir::new("keystore");
    let layout = ServerLayout::new(&tmp.0);
    let keystore = Keystore::from_layout(&layout);
    let (_loaded, _recovery) = keystore.init(
        1_700_000_000_000,
        Some("Original".into()),
        Some("orig.dev".into()),
        vec!["http://127.0.0.1:8080".into()],
        false,
    )?;

    let updated = keystore.update_profile_offline(
        &IdentityProfilePatch {
            display_name: FieldPatch::Set("Updated Studio".into()),
            handle: FieldPatch::Clear,
            endpoints: Some(vec!["https://om.studio.dev/".into()]),
        },
        1_700_000_005_000,
    )?;
    assert_eq!(updated.profile.version, 2);
    assert_eq!(
        updated.profile.display_name.as_deref(),
        Some("Updated Studio")
    );
    assert_eq!(updated.profile.handle, None);
    assert_eq!(updated.profile.endpoints, vec!["https://om.studio.dev"]);
    let (_log, verified) = keystore.load_public()?;
    assert_eq!(verified.profile.version, 2);

    let profile_path = layout.identity_dir().join(IDENTITY_PROFILE_FILE);
    let raw = fs::read_to_string(&profile_path)?;
    let tampered = raw.replace("Updated Studio", "Impostor");
    assert_ne!(raw, tampered);
    fs::write(&profile_path, tampered)?;

    let Err(err) = keystore.load_public() else {
        return Err("tampered profile must fail verification".into());
    };
    assert!(
        err.to_string().contains("signature"),
        "unexpected error: {err}"
    );
    Ok(())
}

#[test]
fn execute_init_creates_partitioned_layout_and_starter_config() -> TestResult {
    let tmp = TempDir::new("init");
    let config_path = ServerLayout::new(&tmp.0).default_config_path();
    let mut cfg = DaemonConfig::default();
    "127.0.0.1:8088".clone_into(&mut cfg.server.bind);
    cfg.server.advertised_endpoints = vec!["http://127.0.0.1:8088".to_owned()];
    cfg.storage = StorageSection::InMemory {};
    cfg.workspace.dir = PathBuf::from(WORKSPACE_DIR_NAME);
    cfg.logging.format = LogFormat::Json;
    cfg.logging.file.enabled = true;
    "smart".clone_into(&mut cfg.kernel.default_model);

    let init = execute_init(
        InitParams {
            data_dir: tmp.0.clone(),
            config_path: config_path.clone(),
            config: cfg,
            display_name: Some("Eric's Core".to_owned()),
            handle: Some("eric.dev".to_owned()),
            force: false,
        },
        1_700_000_000_000,
    )?;
    assert!(init.config_written);
    assert!(init.layout.identity_dir().is_dir());
    assert!(init.layout.storage_dir().is_dir());
    assert!(init.layout.logs_dir().is_dir());
    assert!(init.layout.workspace_dir().is_dir());

    let raw_cfg = fs::read_to_string(&config_path)?;
    assert!(
        !raw_cfg.contains("[identity]"),
        "config.toml must not contain [identity]"
    );
    assert!(raw_cfg.contains("schema_version = 1"));
    assert!(raw_cfg.contains("backend = \"in_memory\""));
    assert!(raw_cfg.contains("[workspace]"));
    assert!(raw_cfg.contains("[logging]"));

    let reloaded = DaemonConfig::load_from_file(&config_path)?;
    reloaded.validate()?;
    assert_eq!(reloaded.server.bind, "127.0.0.1:8088");
    assert_eq!(reloaded.logging.format, LogFormat::Json);
    assert!(reloaded.logging.file.enabled);
    assert_eq!(reloaded.kernel.default_model, "smart");

    let (log, profile) = Keystore::from_layout(&init.layout).load_public()?;
    assert_eq!(log.machine_id, init.machine_id);
    assert_eq!(profile.profile.display_name.as_deref(), Some("Eric's Core"));
    assert_eq!(profile.profile.handle.as_deref(), Some("eric.dev"));
    Ok(())
}
