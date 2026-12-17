// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for single-track `0600 secrets.env` overlay, CLI parsing for `--flow` and
//! `config probe`, and provider credential inspection tables.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use host::theme::ColorMode;
use o_machine_server::assembly::run_preflight_with_env;
use o_machine_server::cli::ui::render_provider_env_table;
use o_machine_server::env::OMACHINE_RECOVERY_KEY;
use o_machine_server::{
    DaemonConfig, EnvSource, SecretEnvOverlay, ServerLayout, custom_provider_env_var,
    upsert_secrets_env_atomic,
};
use oracle::ModelCatalog;

use crate::TestResult;

static COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "o-machine-secrets-unit-{label}-{}-{n}",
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
fn secrets_env_overlay_parses_dotenv_enforces_precedence_and_redacts_debug() -> TestResult {
    let raw = r#"
# Operator comment
OPENAI_API_KEY=sk-from-file
export ANTHROPIC_API_KEY="sk-ant-\"quoted\""
GEMINI_API_KEY='sk-literal-#hash'
CUSTOM_INLINE=val123 # trailing note
"#;
    let overlay = SecretEnvOverlay::from_dotenv_str(raw, "secrets.env")?;
    assert_eq!(
        overlay.lookup_with_source_using("OPENAI_API_KEY", |_| None),
        Some(("sk-from-file".to_owned(), EnvSource::SecretsFile))
    );
    assert_eq!(
        overlay.lookup_with_source_using("ANTHROPIC_API_KEY", |_| None),
        Some(("sk-ant-\"quoted\"".to_owned(), EnvSource::SecretsFile))
    );
    assert_eq!(
        overlay.lookup_with_source_using("GEMINI_API_KEY", |_| None),
        Some(("sk-literal-#hash".to_owned(), EnvSource::SecretsFile))
    );
    assert_eq!(
        overlay.lookup_with_source_using("CUSTOM_INLINE", |_| None),
        Some(("val123".to_owned(), EnvSource::SecretsFile))
    );

    // secrets.env (per-instance) takes precedence over ambient process env,
    // while ambient process env fills any key not present in secrets.env.
    assert_eq!(
        overlay.lookup_with_source_using("OPENAI_API_KEY", |k| {
            (k == "OPENAI_API_KEY").then(|| "sk-from-process".to_owned())
        }),
        Some(("sk-from-file".to_owned(), EnvSource::SecretsFile))
    );
    assert_eq!(
        overlay.lookup_with_source_using("DEEPSEEK_API_KEY", |k| {
            (k == "DEEPSEEK_API_KEY").then(|| "sk-ds-process".to_owned())
        }),
        Some(("sk-ds-process".to_owned(), EnvSource::Process))
    );

    // Staged wizard key takes top precedence exclusively during pre-save probing.
    let staged = overlay.with_staged(&BTreeMap::from([(
        "OPENAI_API_KEY".to_owned(),
        "sk-staged-new".to_owned(),
    )]));
    assert_eq!(
        staged.lookup_with_source_using("OPENAI_API_KEY", |k| {
            (k == "OPENAI_API_KEY").then(|| "sk-from-process".to_owned())
        }),
        Some(("sk-staged-new".to_owned(), EnvSource::Staged))
    );

    // Debug output must never leak secret values.
    let dbg = format!("{staged:?}");
    assert!(!dbg.contains("sk-from-file"));
    assert!(!dbg.contains("sk-staged-new"));
    assert!(dbg.contains("OPENAI_API_KEY"));

    // Provider status table always redacts values and explicitly marks overrides.
    let catalog = ModelCatalog::builtin();
    let statuses = overlay.provider_statuses_with(&catalog, |k| match k {
        "OPENAI_API_KEY" => Some("sk-process-shadowed".to_owned()),
        "DEEPSEEK_API_KEY" => Some("sk-ds-process".to_owned()),
        _ => None,
    });
    let openai = statuses
        .iter()
        .find(|s| s.provider_id == "openai")
        .ok_or("missing openai status")?;
    assert_eq!(openai.source, EnvSource::SecretsFile);
    assert!(openai.shadows_process_env);

    let anthropic = statuses
        .iter()
        .find(|s| s.provider_id == "anthropic")
        .ok_or("missing anthropic status")?;
    assert_eq!(anthropic.source, EnvSource::SecretsFile);
    assert!(!anthropic.shadows_process_env);

    let deepseek = statuses
        .iter()
        .find(|s| s.provider_id == "deepseek")
        .ok_or("missing deepseek status")?;
    assert_eq!(deepseek.source, EnvSource::Process);
    assert!(!deepseek.shadows_process_env);

    let table = render_provider_env_table(&statuses, ColorMode::Plain);
    assert!(table.contains("[SET · secrets.env (overrides env)]"));
    assert!(table.contains("[SET · secrets.env]"));
    assert!(table.contains("[SET · process]"));
    assert!(!table.contains("sk-from-file"));
    assert!(!table.contains("sk-process-shadowed"));
    assert!(!table.contains("sk-ds-process"));

    // Malformed lines report line numbers cleanly.
    assert!(SecretEnvOverlay::from_dotenv_str("BROKEN_LINE_NO_EQUALS", "test.env").is_err());
    assert!(SecretEnvOverlay::from_dotenv_str("123BAD=val", "test.env").is_err());
    assert!(SecretEnvOverlay::from_dotenv_str("KEY=\"unterminated", "test.env").is_err());
    Ok(())
}

#[test]
fn upsert_secrets_env_preserves_comments_enforces_0600_and_blocks_recovery_key() -> TestResult {
    let tmp = TempDir::new("upsert");
    let layout = ServerLayout::new(&tmp.0);
    layout.ensure_directories(false)?;
    let path = layout.secrets_env_path();

    // Empty updates never create a file.
    assert!(!upsert_secrets_env_atomic(&path, &BTreeMap::new())?);
    assert!(!path.exists());

    // Offline cold Recovery Key is strictly forbidden from secrets.env.
    assert!(
        upsert_secrets_env_atomic(
            &path,
            &BTreeMap::from([(OMACHINE_RECOVERY_KEY.to_owned(), "om-rec-secret".to_owned())]),
        )
        .is_err()
    );
    assert!(
        upsert_secrets_env_atomic(
            &path,
            &BTreeMap::from([("OPENAI_API_KEY".to_owned(), "line1\nline2".to_owned())]),
        )
        .is_err()
    );

    // First write creates 0600 file.
    assert!(upsert_secrets_env_atomic(
        &path,
        &BTreeMap::from([
            ("OPENAI_API_KEY".to_owned(), "sk-one".to_owned()),
            ("CUSTOM_KEY".to_owned(), "has space #1".to_owned()),
        ]),
    )?);

    // Second write updates one key in place and preserves untouched keys & comments.
    assert!(upsert_secrets_env_atomic(
        &path,
        &BTreeMap::from([
            ("OPENAI_API_KEY".to_owned(), "sk-two".to_owned()),
            ("DEEPSEEK_API_KEY".to_owned(), "sk-ds".to_owned()),
        ]),
    )?);
    let raw = fs::read_to_string(&path)?;
    assert!(raw.contains("# O-Machine Server static provider"));
    let loaded = SecretEnvOverlay::load(&path)?;
    assert_eq!(
        loaded.lookup_with_source_using("OPENAI_API_KEY", |_| None),
        Some(("sk-two".to_owned(), EnvSource::SecretsFile))
    );
    assert_eq!(
        loaded.lookup_with_source_using("CUSTOM_KEY", |_| None),
        Some(("has space #1".to_owned(), EnvSource::SecretsFile))
    );
    assert_eq!(
        loaded.lookup_with_source_using("DEEPSEEK_API_KEY", |_| None),
        Some(("sk-ds".to_owned(), EnvSource::SecretsFile))
    );

    // Oracle assembly & preflight consume secrets.env cleanly even when ambient process env is empty.
    let mut cfg = DaemonConfig::default();
    "deepseek/deepseek-chat".clone_into(&mut cfg.kernel.default_model);
    let secrets_only = |key: &str| {
        loaded
            .lookup_with_source_using(key, |_| None)
            .map(|(value, _)| value)
    };
    let catalog = ModelCatalog::builtin();
    let baseline = cfg.to_oracle_baseline_with_env(&catalog, secrets_only)?;
    assert!(baseline.providers.contains_key("deepseek"));
    let preflight = run_preflight_with_env(&cfg, secrets_only)?;
    assert!(
        !preflight
            .warnings
            .iter()
            .any(|w| w.contains("references provider 'deepseek'"))
    );

    // Unconfigured provider in default_model emits an actionable warning.
    "nonexistent_vendor/model-x".clone_into(&mut cfg.kernel.default_model);
    let preflight_warn = run_preflight_with_env(&cfg, secrets_only)?;
    assert!(
        preflight_warn
            .warnings
            .iter()
            .any(|w| w.contains("references provider 'nonexistent_vendor'"))
    );

    // On Unix, world/group readable secrets.env is rejected fail-fast.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(&path)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
        assert!(SecretEnvOverlay::load(&path).is_err());
    }

    assert_eq!(
        custom_provider_env_var("my-ollama"),
        "OMACHINE_PROVIDER_MY_OLLAMA_API_KEY"
    );
    assert_eq!(
        custom_provider_env_var("___"),
        "OMACHINE_PROVIDER_CUSTOM_API_KEY"
    );
    Ok(())
}

#[test]
fn upsert_secrets_env_deduplicates_preexisting_duplicate_keys_on_update() -> TestResult {
    let tmp = TempDir::new("dedup-secrets");
    let layout = ServerLayout::new(&tmp.0);
    layout.ensure_directories(false)?;
    let path = layout.secrets_env_path();

    host::fs::write_secret_0600_atomic(
        &path,
        b"# operator edited file with duplicate key\nOPENAI_API_KEY=old-first\nOTHER_KEY=keep\nOPENAI_API_KEY=old-second\n",
    )?;
    let updates = BTreeMap::from([(
        "OPENAI_API_KEY".to_owned(),
        "sk-new-authoritative".to_owned(),
    )]);
    assert!(upsert_secrets_env_atomic(&path, &updates)?);

    let reloaded = SecretEnvOverlay::load(&path)?;
    assert_eq!(
        reloaded.lookup_with_source_using("OPENAI_API_KEY", |_| None),
        Some(("sk-new-authoritative".to_owned(), EnvSource::SecretsFile))
    );
    assert_eq!(
        reloaded.lookup_with_source_using("OTHER_KEY", |_| None),
        Some(("keep".to_owned(), EnvSource::SecretsFile))
    );
    let raw = fs::read_to_string(&path)?;
    assert_eq!(raw.matches("OPENAI_API_KEY=").count(), 1);
    Ok(())
}
