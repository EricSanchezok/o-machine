// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use flate2::read::ZlibDecoder;
use host::theme::{ColorMode, running_badge};
use o_machine_server::cli::init::{InitParams, execute_init};
use o_machine_server::cli::ui::{render_adaptive_terminal_qr, render_terminal_qr};
use o_machine_server::{
    DaemonConfig, IDENTITY_PROFILE_FILE, Keystore, LogFormat, SecretEnvOverlay, ServerLayout,
    StorageSection, TerminalGraphics, WORKSPACE_DIR_NAME, detect_terminal_graphics_from,
};
use proto::MachineId;
use proto::identity::{FieldPatch, IdentityProfilePatch};
use proto::pairing::{PAIRING_TICKET_VERSION, PairingTicket};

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
fn terminal_qr_renders_compact_unicode_matrix_for_compact_pairing_uri() -> TestResult {
    let ticket = PairingTicket {
        version: PAIRING_TICKET_VERSION,
        machine_id: MachineId::from_sha256_bytes(&[0x33_u8; 32]),
        endpoints: vec!["http://127.0.0.1:8080".to_owned()],
        code: "om_pair_AQIDBAUGBwgJCgsMDQ4PEA".to_owned(),
        expires_at: 1_796_351_234_567,
    };
    let uri = ticket.to_uri()?;
    let qr = render_terminal_qr(&uri)?;
    let lines: Vec<&str> = qr.lines().collect();
    assert!(!lines.is_empty(), "expected non-empty terminal QR output");
    let max_cols = lines
        .iter()
        .map(|line| line.chars().count())
        .max()
        .unwrap_or(0);
    // Version 5 (37x37) + 1-module quiet zone => 39 cols x 20 rows (compact like lark-cli).
    assert!(
        max_cols <= 43,
        "expected compact QR width <= 43 cols, got {max_cols}"
    );
    assert!(
        lines.len() <= 22,
        "expected compact QR height <= 22 lines, got {}",
        lines.len()
    );

    // Terminal graphics protocol detection honors emulators, multiplexers, non-TTY, and NO_COLOR.
    assert_eq!(
        detect_terminal_graphics_from(true, |k| (k == "TERM_PROGRAM").then(|| "iTerm.app".into())),
        TerminalGraphics::ITerm2
    );
    assert_eq!(
        detect_terminal_graphics_from(true, |k| (k == "TERM_PROGRAM").then(|| "ghostty".into())),
        TerminalGraphics::Kitty
    );
    assert_eq!(
        detect_terminal_graphics_from(true, |k| (k == "TERM").then(|| "xterm-kitty".into())),
        TerminalGraphics::Kitty
    );
    assert_eq!(
        detect_terminal_graphics_from(true, |k| match k {
            "TERM_PROGRAM" => Some("iTerm.app".into()),
            "TMUX" => Some("/tmp/tmux-1000/default,1,0".into()),
            _ => None,
        }),
        TerminalGraphics::UnicodeFallback
    );
    assert_eq!(
        detect_terminal_graphics_from(false, |k| (k == "TERM_PROGRAM").then(|| "iTerm.app".into())),
        TerminalGraphics::UnicodeFallback
    );
    assert_eq!(
        detect_terminal_graphics_from(true, |k| match k {
            "TERM_PROGRAM" => Some("iTerm.app".into()),
            "NO_COLOR" => Some("1".into()),
            _ => None,
        }),
        TerminalGraphics::UnicodeFallback
    );

    // Adaptive renderer emits valid square PNG payloads for iTerm2 and Kitty protocols.
    let iterm = render_adaptive_terminal_qr(&uri, TerminalGraphics::ITerm2, "  ")?;
    assert!(iterm.starts_with("  \x1b]1337;File="));
    assert!(iterm.contains("width=180px;height=180px;preserveAspectRatio=1;inline=1:"));
    let b64_png = iterm
        .split_once("inline=1:")
        .and_then(|(_, rest)| rest.strip_suffix('\x07'))
        .ok_or("missing iTerm2 inline PNG payload")?;
    let png = BASE64_STANDARD.decode(b64_png)?;
    assert_eq!(&png[0..8], b"\x89PNG\r\n\x1a\n");
    assert_eq!(&png[12..16], b"IHDR");
    let png_w = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
    let png_h = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
    assert_eq!(png_w, png_h, "inline QR PNG must be strictly 1:1 square");
    assert!(png_w >= 200);
    // Verify IDAT chunk zlib stream decompresses cleanly to exact (1 + width) * height scanlines.
    assert_eq!(&png[37..41], b"IDAT");
    let idat_len = usize::try_from(u32::from_be_bytes([png[33], png[34], png[35], png[36]]))?;
    let mut decoder = ZlibDecoder::new(&png[41..41 + idat_len]);
    let mut raw_pixels = Vec::new();
    decoder.read_to_end(&mut raw_pixels)?;
    assert_eq!(
        raw_pixels.len(),
        (usize::try_from(png_w)? + 1) * usize::try_from(png_h)?
    );

    let kitty = render_adaptive_terminal_qr(&uri, TerminalGraphics::Kitty, "  ")?;
    assert!(kitty.starts_with("  \x1b_Ga=T,f=100,t=d,q=2,m="));
    assert!(kitty.ends_with("\x1b\\"));

    assert_eq!(
        running_badge("Running", "Press Ctrl+C to stop", ColorMode::Plain),
        "[running] Press Ctrl+C to stop"
    );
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
            secret_entries: BTreeMap::new(),
            force: false,
        },
        1_700_000_000_000,
    )?;
    assert!(init.config_written);
    assert!(!init.secrets_written);
    assert!(!init.secrets_path.exists());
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
