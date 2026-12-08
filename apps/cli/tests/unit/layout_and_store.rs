// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use kernel::identity::generate_identity;
use o_machine_cli::{
    ClientLayout, ConnectionTarget, MachineStore, StoredToken, TargetOptions, validate_machine_name,
};
use proto::identity::IdentitySnapshot;
use proto::{PlaneAccess, SourceId};
use sdk::{ClientConfig, OMachineClient, PairedClient};

use crate::TestResult;

static COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "o-machine-cli-unit-{label}-{}-{n}",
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

fn synthetic_paired_client(
    endpoint: &str,
    token: &str,
    display_name: Option<&str>,
    handle: Option<&str>,
) -> Result<PairedClient, Box<dyn std::error::Error>> {
    let generated = generate_identity(
        1_700_000_000_000,
        display_name.map(str::to_owned),
        handle.map(str::to_owned),
        vec![endpoint.to_owned()],
    );
    let machine_id = generated.log.machine_id.clone();
    let mut cfg = ClientConfig::new(endpoint, token);
    cfg.expected_machine_id = Some(machine_id.clone());
    cfg.allow_insecure_http = !sdk::is_secure_or_loopback_endpoint(endpoint);
    let client = OMachineClient::new(cfg)?;
    Ok(PairedClient {
        client,
        machine_id: machine_id.clone(),
        token: token.to_owned(),
        token_id: "tok_test_1".to_owned(),
        source_id: SourceId::new("cli:mac")?,
        label: Some("MacBook".to_owned()),
        planes: PlaneAccess {
            data: true,
            control: true,
            extension: false,
        },
        extension: None,
        identity: IdentitySnapshot {
            machine_id,
            log: generated.log,
            profile: generated.profile,
            proof: None,
        },
    })
}

#[test]
fn client_layout_validates_names_and_rejects_path_traversal() -> TestResult {
    assert_eq!(validate_machine_name("local")?, "local");
    assert_eq!(validate_machine_name("prod.us-1_a")?, "prod.us-1_a");

    for bad in [
        "", "  ", "../etc", "a/b", "a\\b", ".hidden", "-dash", "bad name",
    ] {
        assert!(
            validate_machine_name(bad).is_err(),
            "expected invalid machine name '{bad}' to fail"
        );
    }

    let tmp = TempDir::new("layout");
    let layout = ClientLayout::new(&tmp.0);
    layout.ensure_directories()?;
    assert!(layout.root_dir().is_dir());
    let studio_token = layout.token_path("studio")?;
    let tokens_dir = studio_token.parent().ok_or("missing tokens dir")?;
    assert!(tokens_dir.is_dir());
    assert!(tokens_dir.ends_with("tokens"));
    assert!(layout.token_path("../escape").is_err());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            fs::metadata(layout.root_dir())?.permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(tokens_dir)?.permissions().mode() & 0o777,
            0o700
        );
    }
    Ok(())
}

#[test]
fn machine_store_persists_isolated_0600_tokens_and_manages_multiple_profiles() -> TestResult {
    let tmp = TempDir::new("store");
    let layout = ClientLayout::new(&tmp.0);
    let store = MachineStore::from_layout(&layout);

    let paired_a = synthetic_paired_client(
        "http://127.0.0.1:8080",
        "om_tok_alpha_secret",
        Some("Studio Core"),
        Some("studio.dev"),
    )?;
    let (alias_a, _) = store.save_paired_machine(&paired_a, None, false, 1_700_000_000_000)?;
    assert_eq!(alias_a, "studio.dev");

    // Verify machines.toml never contains the bearer token secret and persists device_label.
    let raw_toml = fs::read_to_string(layout.machines_config_path())?;
    assert!(!raw_toml.contains("om_tok_alpha_secret"));
    assert!(raw_toml.contains("schema_version = 1"));
    assert!(raw_toml.contains("active_machine = \"studio.dev\""));
    assert!(raw_toml.contains("device_label = \"MacBook\""));

    // Verify token file is 0600 and Debug output redacts StoredToken.
    let token_path_a = layout.token_path(&alias_a)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            fs::metadata(&token_path_a)?.permissions().mode() & 0o777,
            0o600
        );
    }
    let loaded = store.load_machine(None)?;
    assert_eq!(loaded.name, "studio.dev");
    assert_eq!(loaded.profile.device_label.as_deref(), Some("MacBook"));
    assert_eq!(loaded.profile.profile_version, 1);
    assert!(!loaded.profile.allow_insecure_http);
    assert_eq!(loaded.token.as_str(), "om_tok_alpha_secret");

    // Replacing a machine token atomically updates both 0600 file and machines.toml token_id.
    store.replace_machine_token("studio.dev", "tok_test_2", "om_tok_alpha_rotated")?;
    let reloaded = store.load_machine(Some("studio.dev"))?;
    assert_eq!(reloaded.profile.token_id, "tok_test_2");
    assert_eq!(reloaded.token.as_str(), "om_tok_alpha_rotated");

    // Refreshing identity metadata advances profile_version and updates endpoints.
    store.refresh_identity_metadata(
        "studio.dev",
        Some("Studio Core v2".to_owned()),
        Some("studio.dev".to_owned()),
        &["https://studio.example.com".to_owned()],
        Some(2),
    )?;
    let refreshed = store.load_machine(Some("studio.dev"))?;
    assert_eq!(refreshed.profile.profile_version, 2);
    assert_eq!(
        refreshed.profile.endpoints,
        vec!["https://studio.example.com".to_owned()]
    );
    assert!(!format!("{:?}", loaded.token).contains("om_tok_alpha_secret"));
    assert_eq!(
        format!("{:?}", StoredToken::new("secret")?),
        "StoredToken([REDACTED])"
    );

    // Second distinct machine with explicit alias becomes active; switching back works cleanly.
    let paired_b = synthetic_paired_client(
        "http://203.0.113.99:9090",
        "om_tok_beta_secret",
        Some("Cloud VPS"),
        None,
    )?;
    let (alias_b, _) =
        store.save_paired_machine(&paired_b, Some("vps"), true, 1_700_000_005_000)?;
    assert_eq!(alias_b, "vps");
    let loaded_b = store.load_machine(None)?;
    assert_eq!(loaded_b.name, "vps");
    assert!(loaded_b.profile.allow_insecure_http);

    store.set_active("studio.dev")?;
    assert_eq!(store.load_machine(None)?.name, "studio.dev");

    // Unix 0644 permission tamper on token file fails fast with chmod 600 remediation.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&token_path_a, fs::Permissions::from_mode(0o644))?;
        let Err(err) = store.load_machine(Some("studio.dev")) else {
            return Err("expected 0644 token file to be rejected".into());
        };
        assert!(err.to_string().contains("chmod 600"));
        fs::set_permissions(&token_path_a, fs::Permissions::from_mode(0o600))?;
    }

    // Removing the active profile deletes its token file and falls back active_machine cleanly.
    store.remove_machine("studio.dev")?;
    assert!(!token_path_a.exists());
    assert_eq!(store.load_machine(None)?.name, "vps");
    Ok(())
}

#[test]
fn machine_store_auto_clears_allow_insecure_http_and_blocks_profile_downgrades() -> TestResult {
    let tmp = TempDir::new("store-upgrade");
    let layout = ClientLayout::new(&tmp.0);
    let store = MachineStore::from_layout(&layout);

    // Loopback pairing with `allow_insecure_http = true` does not stick `allow_insecure_http`.
    let loopback =
        synthetic_paired_client("http://127.0.0.1:9090", "om_tok_loop", Some("Local"), None)?;
    let (_, loop_prof) = store.save_paired_machine(&loopback, Some("local"), true, 1_000)?;
    assert!(!loop_prof.allow_insecure_http);

    // Plaintext remote pairing persists opt-in, then clears on HTTPS migration & rejects downgrade.
    let vps = synthetic_paired_client(
        "http://203.0.113.99:9090",
        "om_tok_vps",
        Some("Cloud VPS"),
        None,
    )?;
    let (_, vps_prof) = store.save_paired_machine(&vps, Some("vps"), true, 2_000)?;
    assert!(vps_prof.allow_insecure_http);

    store.refresh_identity_metadata(
        "vps",
        Some("Cloud VPS v2".to_owned()),
        None,
        &["https://vps.example.com".to_owned()],
        Some(2),
    )?;
    let upgraded = store.load_machine(Some("vps"))?;
    assert!(!upgraded.profile.allow_insecure_http);
    assert_eq!(upgraded.profile.profile_version, 2);

    store.refresh_identity_metadata(
        "vps",
        Some("Downgraded".to_owned()),
        None,
        &["http://203.0.113.99:9090".to_owned()],
        Some(1),
    )?;
    let after_downgrade = store.load_machine(Some("vps"))?;
    assert_eq!(after_downgrade.profile.profile_version, 2);
    assert_eq!(
        after_downgrade.profile.endpoints,
        vec!["https://vps.example.com".to_owned()]
    );
    Ok(())
}

#[test]
fn connection_target_validates_stateless_endpoint_token_pairing() {
    let tmp = TempDir::new("target");

    let missing_tok = ConnectionTarget::resolve(&TargetOptions {
        cli_dir: tmp.0.clone(),
        machine: None,
        endpoint: Some("http://127.0.0.1:8080".to_owned()),
        token: None,
        allow_insecure_http: false,
    });
    assert!(missing_tok.is_err());

    let missing_ep = ConnectionTarget::resolve(&TargetOptions {
        cli_dir: tmp.0.clone(),
        machine: None,
        endpoint: None,
        token: Some("om_tok_test".to_owned()),
        allow_insecure_http: false,
    });
    assert!(missing_ep.is_err());

    let ok = ConnectionTarget::resolve(&TargetOptions {
        cli_dir: tmp.0.clone(),
        machine: None,
        endpoint: Some("http://127.0.0.1:8080".to_owned()),
        token: Some("om_tok_test".to_owned()),
        allow_insecure_http: false,
    });
    assert!(ok.is_ok());

    // Non-loopback plaintext HTTP is rejected unless `--allow-insecure-http` is explicitly set.
    let insecure_blocked = ConnectionTarget::resolve(&TargetOptions {
        cli_dir: tmp.0.clone(),
        machine: None,
        endpoint: Some("http://203.0.113.10:8080".to_owned()),
        token: Some("om_tok_test".to_owned()),
        allow_insecure_http: false,
    });
    assert!(insecure_blocked.is_err());

    let insecure_allowed = ConnectionTarget::resolve(&TargetOptions {
        cli_dir: tmp.0.clone(),
        machine: None,
        endpoint: Some("http://203.0.113.10:8080".to_owned()),
        token: Some("om_tok_test".to_owned()),
        allow_insecure_http: true,
    });
    assert!(insecure_allowed.is_ok());

    // `resolve_credentials` (for companion `om-<name>` CLIs) strips plaintext HTTP from mixed lists
    // and rejects plaintext-only endpoints unless `--allow-insecure-http` is explicitly set.
    let creds_mixed = ConnectionTarget::resolve_credentials(&TargetOptions {
        cli_dir: tmp.0.clone(),
        machine: None,
        endpoint: Some("http://203.0.113.10:8080, https://om.example.com".to_owned()),
        token: Some("om_tok_test".to_owned()),
        allow_insecure_http: false,
    });
    assert_eq!(
        creds_mixed.ok().map(|c| c.endpoints),
        Some(vec!["https://om.example.com".to_owned()])
    );

    let creds_blocked = ConnectionTarget::resolve_credentials(&TargetOptions {
        cli_dir: tmp.0.clone(),
        machine: None,
        endpoint: Some("http://203.0.113.10:8080".to_owned()),
        token: Some("om_tok_test".to_owned()),
        allow_insecure_http: false,
    });
    assert!(creds_blocked.is_err());
}

#[test]
fn machines_toml_migration_guard_rejects_future_schema_version_cleanly() -> TestResult {
    let tmp = TempDir::new("machines-downgrade");
    let layout = ClientLayout::new(&tmp.0);
    layout.ensure_directories()?;
    fs::write(
        layout.machines_config_path(),
        "schema_version = 99\nfuture_field = true\n",
    )?;

    let store = MachineStore::from_layout(&layout);
    let Err(err) = store.load_config() else {
        return Err("expected schema_version 99 machines.toml to be rejected".into());
    };
    let msg = err.to_string();
    assert!(
        msg.contains("schema_version 99") && msg.contains("upgrade om"),
        "expected actionable om upgrade message, got: {msg}"
    );

    fs::write(layout.machines_config_path(), "schema_version = 0\n")?;
    assert!(store.load_config().is_err());
    Ok(())
}
