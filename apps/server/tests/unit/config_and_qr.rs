// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use o_machine_server::config::expand_env_placeholder;
use o_machine_server::{
    IDENTITY_PROFILE_FILE, ServerFileConfig, init_identity, load_public_identity,
    render_terminal_qr,
};
use oracle::{ModelCatalog, WireProtocol};

use crate::TestResult;

static COUNTER: AtomicU64 = AtomicU64::new(1);

fn temp_dir(label: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "o-machine-server-unit-{label}-{}-{n}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    dir
}

#[test]
fn server_config_toml_roundtrip_and_env_placeholder_expansion() -> TestResult {
    let raw_toml = r#"
[server]
bind = "127.0.0.1:9090"
advertised_endpoints = ["https://om.example.com", "http://100.64.0.1:9090"]
max_blob_bytes = 1048576

[identity]
display_name = "Eric's Lab"
handle = "eric.lab"

[kernel]
default_model = "smart"
capability_idle_timeout_secs = 90

[oracle]
discover_from_env = false

[oracle.providers.local]
protocol = "open_ai_chat"
base_url = "http://127.0.0.1:11434/v1"
api_key = "literal-local-token"

[[oracle.routes.default]]
provider = "local"
model = "qwen3:32b"
"#;

    let parsed: ServerFileConfig = toml::from_str(raw_toml)?;
    assert_eq!(parsed.server.bind, "127.0.0.1:9090");
    assert_eq!(parsed.identity.display_name.as_deref(), Some("Eric's Lab"));
    assert_eq!(parsed.identity.handle.as_deref(), Some("eric.lab"));
    assert_eq!(parsed.kernel.default_model, "smart");
    assert_eq!(parsed.kernel.capability_idle_timeout_secs, 90);

    let oracle_cfg = parsed.to_oracle_config(&ModelCatalog::builtin())?;
    let local = oracle_cfg
        .providers
        .get("local")
        .ok_or("missing local provider")?;
    assert_eq!(local.protocol, WireProtocol::OpenAiChat);
    assert_eq!(local.api_key.as_deref(), Some("literal-local-token"));
    assert!(oracle_cfg.routes.contains_key("default"));

    // Missing env var placeholder fails fast instead of silently passing "${...}" upstream.
    let Err(err) = expand_env_placeholder("${OMACHINE_DEFINITELY_UNSET_VAR_99999}") else {
        return Err("unset env placeholder must error".into());
    };
    assert!(
        err.to_string()
            .contains("OMACHINE_DEFINITELY_UNSET_VAR_99999")
    );
    assert_eq!(expand_env_placeholder("plain-value")?, "plain-value");
    Ok(())
}

#[test]
fn terminal_qr_renders_non_empty_unicode_matrix() -> TestResult {
    let qr = render_terminal_qr("om://pair?v=1&data=example-payload")?;
    assert!(!qr.trim().is_empty());
    assert!(qr.lines().count() >= 10);
    Ok(())
}

#[test]
fn load_public_identity_rejects_tampered_profile_signature() -> TestResult {
    let dir = temp_dir("tamper");
    let (_loaded, _recovery) = init_identity(
        &dir,
        1_700_000_000_000,
        Some("Original".into()),
        None,
        vec!["http://127.0.0.1:8080".into()],
        false,
    )?;
    let (_log, signed_profile) = load_public_identity(&dir)?;
    assert_eq!(
        signed_profile.profile.display_name.as_deref(),
        Some("Original")
    );

    // Tamper with display_name on disk without updating the Ed25519 signature.
    let profile_path = dir.join(IDENTITY_PROFILE_FILE);
    let raw = fs::read_to_string(&profile_path)?;
    let tampered = raw.replace("Original", "Impostor");
    assert_ne!(raw, tampered);
    fs::write(&profile_path, tampered)?;

    let Err(err) = load_public_identity(&dir) else {
        let _ = fs::remove_dir_all(&dir);
        return Err("tampered profile must fail verification".into());
    };
    assert!(
        err.to_string().contains("signature"),
        "unexpected error: {err}"
    );
    let _ = fs::remove_dir_all(&dir);
    Ok(())
}
