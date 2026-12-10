// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::BTreeMap;
use std::fs;

use o_machine_homie_core::contract::ThemeMode;
use o_machine_homie_core::store::{
    HomieStore, MACHINES_SCHEMA_VERSION, MachineProfile, PersistedSettings,
    PersistedWorkspacePrefs, SETTINGS_SCHEMA_VERSION, StoredToken, derive_machine_name,
    normalize_machine_label, validate_machine_name,
};
use o_machine_homie_core::{HomieError, HomieLayout};
use proto::{PlaneAccess, SourceId};
use tempfile::TempDir;

use crate::TestResult;

fn sample_profile(endpoint: &str, source_id: &str) -> TestResult<MachineProfile> {
    Ok(MachineProfile {
        machine_id: None,
        endpoints: vec![endpoint.to_owned()],
        source_id: SourceId::new(source_id)?,
        device_label: Some("Homie Test".to_owned()),
        token_id: "tok_test_1".to_owned(),
        label: None,
        display_name: Some("Home Server".to_owned()),
        handle: Some("home.local".to_owned()),
        planes: PlaneAccess::FULL,
        paired_at_ms: 1_700_000_000_000,
        profile_version: 1,
        allow_insecure_http: false,
        workspace_extension_id: None,
    })
}

#[test]
fn settings_round_trip_and_refuse_newer_schema_version() -> TestResult {
    let dir = TempDir::new()?;
    let layout = HomieLayout::new(dir.path());
    let store = HomieStore::new(layout.clone());

    let mut doc = PersistedSettings::default();
    doc.preferences.theme = ThemeMode::Dark;
    doc.preferences.wake_shortcut = "CmdOrCtrl+Shift+Space".to_owned();
    doc.local_workspace = PersistedWorkspacePrefs {
        enabled: true,
        root_dir: Some("/tmp/my-workspace".to_owned()),
    };
    store.save_settings(&doc)?;

    let loaded = store.load_settings()?;
    assert_eq!(loaded, doc);

    let future = format!("schema_version = {}\n", SETTINGS_SCHEMA_VERSION + 1);
    fs::write(layout.settings_path(), future)?;
    let err = store.load_settings();
    assert!(matches!(err, Err(HomieError::Store(_))));
    Ok(())
}

#[test]
fn machine_name_validation_and_derivation_reject_traversal() -> TestResult {
    assert_eq!(validate_machine_name("home-mac.1")?, "home-mac.1");
    for bad in ["", " ", "../evil", "a/b", "a\\b", "-leading", ".dot"] {
        assert!(
            matches!(
                validate_machine_name(bad),
                Err(HomieError::InvalidArgument(_))
            ),
            "expected '{bad}' to be rejected"
        );
    }

    let mut existing = BTreeMap::new();
    let p = sample_profile("http://127.0.0.1:8080", "desktop:1")?;
    let first = derive_machine_name(None, "Eric's MacBook Pro", &existing)?;
    assert_eq!(first, "eric-s-macbook-pro");
    existing.insert(first.clone(), p);
    let second = derive_machine_name(None, "Eric's MacBook Pro", &existing)?;
    assert_eq!(second, "eric-s-macbook-pro-2");
    Ok(())
}

#[test]
fn machine_store_enforces_0600_tokens_and_cleans_up_on_remove() -> TestResult {
    let dir = TempDir::new()?;
    let layout = HomieLayout::new(dir.path());
    let store = HomieStore::new(layout.clone());

    let tok_a = StoredToken::new("om1_secret_alpha")?;
    assert_eq!(format!("{tok_a:?}"), "StoredToken([REDACTED])");
    let tok_b = StoredToken::new("om1_secret_beta")?;

    store.upsert_machine(
        "alpha",
        sample_profile("https://alpha.example.com", "desktop:a")?,
        &tok_a,
        true,
    )?;
    store.upsert_machine(
        "beta",
        sample_profile("https://beta.example.com", "desktop:b")?,
        &tok_b,
        false,
    )?;

    let ws_tok = StoredToken::new("om1_secret_ws_alpha")?;
    let ws_path = store.save_workspace_token("alpha", "ws-homie-alpha", &ws_tok)?;
    assert!(ws_path.is_file());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let dev_token_path = layout.tokens_dir().join("alpha.token");
        let mode = fs::metadata(&dev_token_path)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "device token file must be strict 0600");
        let ws_mode = fs::metadata(&ws_path)?.permissions().mode() & 0o777;
        assert_eq!(ws_mode, 0o600, "workspace token file must be strict 0600");
        let dir_mode = fs::metadata(layout.tokens_dir())?.permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "tokens dir must be strict 0700");

        // Corrupting permissions to 0644 must cause load_machine to fail closed.
        fs::set_permissions(&dev_token_path, fs::Permissions::from_mode(0o644))?;
        assert!(matches!(
            store.load_machine("alpha"),
            Err(HomieError::Store(_))
        ));
        fs::set_permissions(&dev_token_path, fs::Permissions::from_mode(0o600))?;
    }

    // Identity profile updates obey monotonic profile_version (no downgrade).
    store.update_machine_identity(
        "alpha",
        3,
        Some("Alpha New".to_owned()),
        None,
        &["https://alpha-v3.example.com".to_owned()],
    )?;
    store.update_machine_identity(
        "alpha",
        2,
        Some("Stale Downgrade".to_owned()),
        None,
        &["https://stale.example.com".to_owned()],
    )?;
    let loaded = store.load_machine("alpha")?;
    assert_eq!(loaded.profile.profile_version, 3);
    assert_eq!(loaded.profile.display_name.as_deref(), Some("Alpha New"));
    assert_eq!(
        loaded.profile.endpoints,
        vec!["https://alpha-v3.example.com".to_owned()]
    );
    assert_eq!(loaded.token.as_str(), "om1_secret_alpha");

    // Local display label persists atomically, clears on blank input, rejects invalid control chars,
    // and never disturbs 0600 bearer token files or server display_name.
    assert_eq!(normalize_machine_label(Some("   "))?, None);
    assert!(matches!(
        normalize_machine_label(Some("bad\nlabel")),
        Err(HomieError::InvalidArgument(_))
    ));
    store.rename_machine("alpha", Some("  阿里云主脑  "))?;
    let renamed = store.load_machine("alpha")?;
    assert_eq!(renamed.profile.label.as_deref(), Some("阿里云主脑"));
    assert_eq!(renamed.profile.display_name.as_deref(), Some("Alpha New"));
    assert_eq!(renamed.token.as_str(), "om1_secret_alpha");
    let (_, summaries) = store.list_machine_summaries()?;
    let alpha_summary = summaries
        .iter()
        .find(|m| m.name == "alpha")
        .ok_or("alpha summary missing")?;
    assert_eq!(alpha_summary.label.as_deref(), Some("阿里云主脑"));

    store.rename_machine("alpha", Some("   "))?;
    assert_eq!(store.load_machine("alpha")?.profile.label, None);

    // Removing active machine deletes both token files and promotes remaining machine.
    let next_active = store.remove_machine("alpha")?;
    assert_eq!(next_active.as_deref(), Some("beta"));
    assert!(!layout.tokens_dir().join("alpha.token").exists());
    assert!(!ws_path.exists());

    // Newer machines.toml schema_version is refused cleanly.
    fs::write(
        layout.machines_path(),
        format!("schema_version = {}\n", MACHINES_SCHEMA_VERSION + 1),
    )?;
    assert!(matches!(store.load_machines(), Err(HomieError::Store(_))));
    Ok(())
}
