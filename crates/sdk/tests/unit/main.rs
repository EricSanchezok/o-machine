// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for `sdk` (`client`, `ext-daemon`, and `ext-cli` feature-gated surfaces).

#[cfg(feature = "client")]
#[test]
fn client_surface_normalizes_endpoints_and_builds_config() {
    use sdk::{ClientConfig, OMachineClient, normalize_endpoint_url};

    assert_eq!(
        normalize_endpoint_url("http://127.0.0.1:8080/")
            .ok()
            .as_deref(),
        Some("http://127.0.0.1:8080")
    );
    let client = OMachineClient::new(ClientConfig::new("http://127.0.0.1:8080", "tok"))
        .unwrap_or_else(|err| panic!("expected valid OMachineClient: {err}"));
    assert_eq!(client.endpoints(), vec!["http://127.0.0.1:8080".to_owned()]);
}

#[cfg(feature = "ext-daemon")]
#[test]
fn load_daemon_env_validates_id_source_binding_and_redacts_debug()
-> Result<(), Box<dyn std::error::Error>> {
    use std::collections::HashMap;

    use sdk::daemon::{DAEMON_ENV_SPECS, load_daemon_env_from};

    assert!(DAEMON_ENV_SPECS.iter().any(|s| s.name == "RUST_LOG"));
    let mut vars = HashMap::from([
        ("OMACHINE_EXT_ENDPOINT", "http://127.0.0.1:8080"),
        ("OMACHINE_EXT_TOKEN", "ephemeral-secret-xyz"),
        ("OMACHINE_EXT_ID", "demo-ext"),
        ("OMACHINE_EXT_SOURCE_ID", "ext:demo-ext"),
        ("OMACHINE_EXT_DATA_DIR", "/tmp/ext-data"),
        ("OMACHINE_EXT_WORKSPACE_DIR", "/tmp/workspace"),
    ]);

    let loaded = load_daemon_env_from(|k| vars.get(k).map(|v| (*v).to_owned()))?;
    assert_eq!(loaded.extension_id.as_str(), "demo-ext");
    assert_eq!(loaded.source_id.as_str(), "ext:demo-ext");
    let dbg = format!("{loaded:?}");
    assert!(dbg.contains("[REDACTED]"));
    assert!(!dbg.contains("ephemeral-secret-xyz"));

    // Mismatched OMACHINE_EXT_SOURCE_ID is rejected.
    vars.insert("OMACHINE_EXT_SOURCE_ID", "ext:other");
    assert!(load_daemon_env_from(|k| vars.get(k).map(|v| (*v).to_owned())).is_err());

    // Invalid ExtensionId is rejected.
    vars.insert("OMACHINE_EXT_ID", "bad_underscore");
    vars.remove("OMACHINE_EXT_SOURCE_ID");
    assert!(load_daemon_env_from(|k| vars.get(k).map(|v| (*v).to_owned())).is_err());
    Ok(())
}

#[cfg(feature = "ext-cli")]
#[test]
fn cli_target_redacts_token_and_builds_client() {
    use sdk::cli::{CLI_ENV_SPECS, ExtensionCliTarget};

    assert!(CLI_ENV_SPECS.iter().any(|s| s.name == "OMACHINE_ENDPOINT"));
    let target = ExtensionCliTarget {
        endpoints: vec![
            "http://127.0.0.1:8080".to_owned(),
            "https://node.example.com".to_owned(),
        ],
        token: Some("super-secret-cli-token".to_owned()),
        machine_id: None,
        json: false,
    };
    let dbg = format!("{target:?}");
    assert!(dbg.contains("[REDACTED]"));
    assert!(!dbg.contains("super-secret-cli-token"));
    let client = target
        .build_client()
        .unwrap_or_else(|e| panic!("expected valid multi-endpoint client: {e}"));
    assert_eq!(
        client.endpoints(),
        vec![
            "http://127.0.0.1:8080".to_owned(),
            "https://node.example.com".to_owned()
        ]
    );

    // Single comma-delimited entry also splits cleanly into failover endpoints.
    let comma_target = ExtensionCliTarget {
        endpoints: vec!["http://127.0.0.1:8081, https://backup.example.com".to_owned()],
        token: Some("tok".to_owned()),
        machine_id: None,
        json: false,
    };
    let comma_client = comma_target
        .build_client()
        .unwrap_or_else(|e| panic!("expected comma-separated endpoints parsed: {e}"));
    assert_eq!(comma_client.endpoints().len(), 2);

    let missing_tok = ExtensionCliTarget {
        endpoints: vec!["http://127.0.0.1:8080".to_owned()],
        token: None,
        machine_id: None,
        json: false,
    };
    assert!(missing_tok.build_client().is_err());
    assert!(ExtensionCliTarget::is_json_env_set_from(|k| {
        (k == "OMACHINE_JSON").then(|| "1".to_owned())
    }));
}
