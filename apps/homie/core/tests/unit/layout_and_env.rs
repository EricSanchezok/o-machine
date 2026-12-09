// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::path::PathBuf;

use o_machine_homie_core::{
    ENV_SPECS, HomieLayout, OMACHINE_ALLOW_INSECURE_HTTP, OMACHINE_ENDPOINT, OMACHINE_HOMIE_DIR,
    OMACHINE_HOMIE_LOG_LEVEL, OMACHINE_HOMIE_WORKSPACE_BIN, OMACHINE_TOKEN, resolve_env_from,
};

#[test]
fn env_specs_enforce_canonical_omachine_prefix_and_secret_marking() {
    assert!(!ENV_SPECS.is_empty());
    for spec in ENV_SPECS {
        assert!(
            spec.name.starts_with("OMACHINE_"),
            "env var '{}' must start with 'OMACHINE_'",
            spec.name
        );
        if spec.name == OMACHINE_TOKEN {
            assert!(spec.secret, "OMACHINE_TOKEN must be marked secret");
        }
    }
}

#[test]
fn resolve_env_prefers_explicit_homie_dir_over_home() {
    let resolved = resolve_env_from(|key| match key {
        "HOME" => Some("/Users/demo".to_owned()),
        OMACHINE_HOMIE_DIR => Some("/custom/homie-data".to_owned()),
        OMACHINE_HOMIE_WORKSPACE_BIN => Some("/opt/oms-ext-workspace".to_owned()),
        OMACHINE_HOMIE_LOG_LEVEL => Some("debug".to_owned()),
        OMACHINE_ENDPOINT => Some("http://127.0.0.1:8080".to_owned()),
        OMACHINE_TOKEN => Some("om1_secret_value".to_owned()),
        OMACHINE_ALLOW_INSECURE_HTTP => Some("true".to_owned()),
        _ => None,
    });
    assert_eq!(resolved.homie_dir, PathBuf::from("/custom/homie-data"));
    assert_eq!(
        resolved.workspace_bin,
        Some(PathBuf::from("/opt/oms-ext-workspace"))
    );
    assert_eq!(resolved.log_level.as_deref(), Some("debug"));
    assert_eq!(resolved.endpoint.as_deref(), Some("http://127.0.0.1:8080"));
    assert!(resolved.has_token_override);
    assert!(resolved.allow_insecure_http);

    let debug_str = format!("{resolved:?}");
    assert!(!debug_str.contains("om1_secret_value"));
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
