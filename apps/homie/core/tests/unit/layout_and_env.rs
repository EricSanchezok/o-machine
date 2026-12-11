// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::path::PathBuf;

use o_machine_homie_core::{
    ENV_SPECS, HomieLayout, OMACHINE_HOMIE_DIR, OMACHINE_HOMIE_LOG_LEVEL,
    OMACHINE_HOMIE_WORKSPACE_BIN, resolve_env_from,
};

#[test]
fn env_specs_enforce_canonical_omachine_homie_prefix() {
    assert_eq!(ENV_SPECS.len(), 3);
    for spec in ENV_SPECS {
        assert!(
            spec.name.starts_with("OMACHINE_HOMIE_"),
            "env var '{}' must start with 'OMACHINE_HOMIE_'",
            spec.name
        );
    }
}

#[test]
fn resolve_env_prefers_explicit_homie_dir_over_home() {
    let resolved = resolve_env_from(|key| match key {
        "HOME" => Some("/Users/demo".to_owned()),
        OMACHINE_HOMIE_DIR => Some("/custom/homie-data".to_owned()),
        OMACHINE_HOMIE_WORKSPACE_BIN => Some("/opt/oms-ext-workspace".to_owned()),
        OMACHINE_HOMIE_LOG_LEVEL => Some("debug".to_owned()),
        _ => None,
    });
    assert_eq!(resolved.homie_dir, PathBuf::from("/custom/homie-data"));
    assert_eq!(
        resolved.workspace_bin,
        Some(PathBuf::from("/opt/oms-ext-workspace"))
    );
    assert_eq!(resolved.log_level.as_deref(), Some("debug"));
}

#[test]
fn resolve_env_falls_back_through_home_userprofile_and_trims_whitespace() {
    let from_home = resolve_env_from(|key| match key {
        OMACHINE_HOMIE_DIR => Some("   ".to_owned()),
        "HOME" => Some("  /Users/alice  ".to_owned()),
        OMACHINE_HOMIE_WORKSPACE_BIN | OMACHINE_HOMIE_LOG_LEVEL => Some("\t \n".to_owned()),
        _ => None,
    });
    assert_eq!(
        from_home.homie_dir,
        PathBuf::from("/Users/alice/.o-machine-homie")
    );
    assert!(from_home.workspace_bin.is_none());
    assert!(from_home.log_level.is_none());

    let from_userprofile = resolve_env_from(|key| match key {
        "USERPROFILE" => Some("C:\\Users\\alice".to_owned()),
        _ => None,
    });
    assert_eq!(
        from_userprofile.homie_dir,
        PathBuf::from("C:\\Users\\alice").join(".o-machine-homie")
    );

    let fallback = resolve_env_from(|_| None);
    assert_eq!(fallback.homie_dir, PathBuf::from(".o-machine-homie"));
}

#[test]
fn homie_layout_partitions_settings_machines_tokens_and_workspace() {
    let layout = HomieLayout::new("/Users/demo/.o-machine-homie");
    assert_eq!(
        layout.settings_path(),
        PathBuf::from("/Users/demo/.o-machine-homie/settings.toml")
    );
    assert_eq!(
        layout.machines_path(),
        PathBuf::from("/Users/demo/.o-machine-homie/machines.toml")
    );
    assert_eq!(
        layout.tokens_dir(),
        PathBuf::from("/Users/demo/.o-machine-homie/tokens")
    );
    assert_eq!(
        layout.default_workspace_dir(),
        PathBuf::from("/Users/demo/.o-machine-homie/workspace")
    );
}
