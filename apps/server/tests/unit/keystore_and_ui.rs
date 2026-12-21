// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use o_machine_server::cli::init::{InitParams, execute_init};
use o_machine_server::{
    DaemonConfig, IDENTITY_PROFILE_FILE, Keystore, LogFormat, SecretEnvOverlay, ServerLayout,
    StorageSection, WORKSPACE_DIR_NAME,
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
            secret_entries: BTreeMap::new(),
            force: false,
        },
        1_700_000_000_000,
    )?;
    assert!(init.config_written);
    assert!(!init.secrets_written);
    assert!(!init.secrets_path.exists());
    assert!(init.layout.identity_dir().is_dir());
    assert!(
        init.layout
            .sqlite_db_path()
            .parent()
            .is_some_and(std::path::Path::is_dir)
    );
    assert!(init.layout.logs_dir().is_dir());
    assert!(init.layout.workspace_dir().is_dir());

    let raw_cfg = fs::read_to_string(&config_path)?;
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

    // Re-init with staged secret_entries writes 0600 secrets.env without leaking plaintext into config.toml.
    let tmp_sec = TempDir::new("init-secrets");
    let cfg_path_sec = ServerLayout::new(&tmp_sec.0).default_config_path();
    let mut sec_cfg = DaemonConfig::default();
    "openai/gpt-5.2".clone_into(&mut sec_cfg.kernel.default_model);
    let init_sec = execute_init(
        InitParams {
            data_dir: tmp_sec.0.clone(),
            config_path: cfg_path_sec.clone(),
            config: sec_cfg,
            display_name: None,
            handle: None,
            secret_entries: BTreeMap::from([(
                "OPENAI_API_KEY".to_owned(),
                "sk-test-123".to_owned(),
            )]),
            force: false,
        },
        1_700_000_000_000,
    )?;
    assert!(init_sec.secrets_written);
    assert!(init_sec.secrets_path.is_file());
    assert!(!fs::read_to_string(&cfg_path_sec)?.contains("sk-test-123"));
    let loaded_overlay = SecretEnvOverlay::load(&init_sec.secrets_path)?;
    assert_eq!(
        loaded_overlay.lookup_with_source_using("OPENAI_API_KEY", |_| None),
        Some((
            "sk-test-123".to_owned(),
            o_machine_server::EnvSource::SecretsFile
        ))
    );
    Ok(())
}

#[test]
fn extension_host_env_strips_sensitive_credentials_and_linker_vars() {
    let host_env = o_machine_server::env::build_extension_host_env_from([
        ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
        ("OPENAI_API_KEY".to_owned(), "sk-secret".to_owned()),
        (
            "OPENAI_BASE_URL".to_owned(),
            "https://api.example.com".to_owned(),
        ),
        ("AWS_REGION".to_owned(), "us-west-2".to_owned()),
        ("AWS_SECRET_ACCESS_KEY".to_owned(), "aws-secret".to_owned()),
        ("AWS_SESSION_TOKEN".to_owned(), "aws-sess".to_owned()),
        ("LD_PRELOAD".to_owned(), "/tmp/evil.so".to_owned()),
        (
            "DYLD_INSERT_LIBRARIES".to_owned(),
            "/tmp/evil.dylib".to_owned(),
        ),
        ("OMACHINE_TOKEN".to_owned(), "om_tok_host".to_owned()),
        ("CUSTOM_SAFE_FLAG".to_owned(), "enabled".to_owned()),
    ]);

    let child_env = host_env.env_for_extension(&[
        "OPENAI_API_KEY".to_owned(),
        "OPENAI_BASE_URL".to_owned(),
        "AWS_REGION".to_owned(),
        "AWS_SECRET_ACCESS_KEY".to_owned(),
        "AWS_SESSION_TOKEN".to_owned(),
        "LD_PRELOAD".to_owned(),
        "DYLD_INSERT_LIBRARIES".to_owned(),
        "OMACHINE_TOKEN".to_owned(),
        "CUSTOM_SAFE_FLAG".to_owned(),
    ]);
    assert_eq!(
        child_env.get("PATH").map(String::as_str),
        Some("/usr/bin:/bin")
    );
    assert_eq!(
        child_env.get("CUSTOM_SAFE_FLAG").map(String::as_str),
        Some("enabled")
    );
    assert_eq!(
        child_env.get("AWS_REGION").map(String::as_str),
        Some("us-west-2")
    );
    assert_eq!(
        child_env.get("OPENAI_BASE_URL").map(String::as_str),
        Some("https://api.example.com")
    );
    assert!(!child_env.contains_key("OPENAI_API_KEY"));
    assert!(!child_env.contains_key("AWS_SECRET_ACCESS_KEY"));
    assert!(!child_env.contains_key("AWS_SESSION_TOKEN"));
    assert!(!child_env.contains_key("LD_PRELOAD"));
    assert!(!child_env.contains_key("DYLD_INSERT_LIBRARIES"));
    assert!(!child_env.contains_key("OMACHINE_TOKEN"));
}

#[test]
fn keystore_iroh_key_0600_persistence_and_profile_sync_invariants() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let ks = o_machine_server::Keystore::new(tmp.path().join("identity"));

    assert!(ks.load_iroh_key_readonly()?.is_none());
    let key1 = ks.load_or_init_iroh_key()?;
    let key2 = ks.load_or_init_iroh_key()?;
    assert_eq!(*key1, *key2, "iroh.key must stay stable across reloads");
    assert_eq!(ks.load_iroh_key_readonly()?.as_deref(), Some(&*key1));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(ks.iroh_key_path())?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "iroh.key must be written with 0600 mode");
    }

    let (loaded, _rec) = ks.init(
        1_000,
        Some("Iroh Node".to_owned()),
        None,
        vec!["https://node.example.com".to_owned()],
        false,
    )?;
    assert_eq!(loaded.profile.profile.version, 1);

    let iroh_uri = "iroh://0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef?relay=https://relay.example.com";
    let synced = ks.sync_iroh_endpoint(loaded, Some(iroh_uri), 2_000)?;
    assert_eq!(synced.profile.profile.version, 2);
    assert_eq!(
        synced.profile.profile.endpoints,
        vec!["https://node.example.com".to_owned(), iroh_uri.to_owned()]
    );

    // Repeating with the exact same URI is a strict no-op (no version bump).
    let idempotent = ks.sync_iroh_endpoint(synced, Some(iroh_uri), 3_000)?;
    assert_eq!(idempotent.profile.profile.version, 2);

    // Disabling strips stale iroh:// and bumps version cleanly.
    let disabled = ks.sync_iroh_endpoint(idempotent, None, 4_000)?;
    assert_eq!(disabled.profile.profile.version, 3);
    assert_eq!(
        disabled.profile.profile.endpoints,
        vec!["https://node.example.com".to_owned()]
    );
    Ok(())
}

#[test]
fn offline_identity_edits_preserve_the_managed_route_and_the_v1_budget() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let ks = Keystore::new(tmp.path().join("identity"));
    let managed = format!("iroh://{}?relay=https://relay.example.com", "a".repeat(64));
    ks.init(1_000, None, None, vec![managed.clone()], false)?;
    let mut patch = IdentityProfilePatch {
        endpoints: Some(vec![
            "wss://node.example.com/".to_owned(),
            "https://node.example.com".to_owned(),
            format!("iroh://{}", "b".repeat(64)),
        ]),
        ..Default::default()
    };
    let updated = ks.update_profile_offline(&patch, 2_000)?;
    assert_eq!(
        updated.profile.endpoints,
        ["https://node.example.com".to_owned(), managed]
    );
    patch.endpoints = Some(vec![format!("https://{}", "a".repeat(256))]);
    assert!(ks.update_profile_offline(&patch, 3_000).is_err());
    assert_eq!(ks.load_public()?.1, updated);
    Ok(())
}
