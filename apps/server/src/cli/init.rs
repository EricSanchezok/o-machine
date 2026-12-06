// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `oms init` subcommand unifying deterministic non-interactive automation
//! (`flags` / `OMACHINE_*` env / `config.toml`) and the interactive streaming setup wizard
//! (`cli::wizard`).

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use clap::{Args, ValueEnum};
use host::fs::{normalize_lexical, write_secret_0600_create_new};
use host::theme::{render_kv_table, success_badge};
use kernel::SystemClock;
use kernel::identity::RecoveryKey;
use proto::MachineId;
use zeroize::Zeroize as _;

use crate::cli::ui::{
    is_interactive_tty, print_recovery_key_banner, print_recovery_key_file_banner,
};
use crate::cli::wizard::run_interactive_init;
use crate::config::{DaemonConfig, LogFormat, StorageSection};
use crate::env::{
    OMACHINE_CONFIG, OMACHINE_DATA_DIR, OMACHINE_RECOVERY_KEY_FILE, apply_env_overrides_from,
    current_working_dir, default_data_dir, detect_color_mode, process_var,
    upsert_secrets_env_atomic,
};
use crate::error::{Result, ServerError};
use crate::keystore::Keystore;
use crate::layout::ServerLayout;

/// Execution mode for `oms init`, preserving clean coexistence between headless
/// automation (Docker / systemd / CI) and interactive SSH onboarding wizards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnboardingMode {
    /// Deterministic flag/env/default execution with zero terminal prompts.
    NonInteractive,
    /// Interactive `cliclack` streaming wizard populating [`InitParams`] before calling [`execute_init`].
    Interactive,
}

/// Interactive onboarding depth selected during `oms init`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum InitFlow {
    /// Guided 3-step setup: Inference first + optional display name, smart defaults for everything else.
    #[default]
    Quickstart,
    /// Full step-by-step setup: directories, model/provider, identity, network, and logging.
    Custom,
}

impl InitFlow {
    /// Canonical human-readable flow label rendered in summary tables.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Quickstart => "quickstart",
            Self::Custom => "custom",
        }
    }
}

/// CLI arguments for `oms init`.
///
/// Config-level flags use `Option<T>` so `DaemonConfig::default()` + `OMACHINE_*` environment
/// overrides remain the single source of truth for defaults and explicit flag detection is exact.
#[derive(Debug, Args)]
#[allow(clippy::struct_excessive_bools)]
pub struct InitArgs {
    /// Host data directory for `identity/`, `data/`, `logs/`, `workspace/`, and starter `config.toml`.
    #[arg(long, env = OMACHINE_DATA_DIR, default_value_os_t = default_data_dir())]
    pub data_dir: PathBuf,
    /// Optional explicit output path for starter `config.toml` (defaults to `<data-dir>/config.toml`).
    #[arg(long, env = OMACHINE_CONFIG)]
    pub config: Option<PathBuf>,
    /// Override TCP bind address written into starter `config.toml`.
    #[arg(long)]
    pub bind: Option<String>,
    /// Override persistence backend written into `[storage]` (`sqlite_fs` or `in_memory`).
    #[arg(long)]
    pub storage: Option<String>,
    /// Override isolated cloud agent workspace path (relative to `<data-dir>` or absolute).
    #[arg(long)]
    pub workspace: Option<PathBuf>,
    /// Override diagnostic log format (`pretty`, `compact`, or `json`).
    #[arg(long)]
    pub log_format: Option<String>,
    /// Enable non-blocking daily rolling file logs under `<data-dir>/logs/`.
    #[arg(long, conflicts_with = "no_log_file")]
    pub log_file: bool,
    /// Explicitly disable rolling file logs (overrides `OMACHINE_LOG_FILE_ENABLED=true`).
    #[arg(long, conflicts_with = "log_file")]
    pub no_log_file: bool,
    /// Override initial primary model alias/ID written into `[kernel].default_model`.
    #[arg(long)]
    pub default_model: Option<String>,
    /// Optional human-readable display name stored in `identity/identity_profile.json`.
    #[arg(long)]
    pub name: Option<String>,
    /// Optional human-readable handle or domain alias stored in `identity/identity_profile.json`.
    #[arg(long)]
    pub handle: Option<String>,
    /// Advertised HTTP(S) endpoints stored in `identity/identity_profile.json` and starter `config.toml`.
    #[arg(long = "endpoint")]
    pub endpoints: Vec<String>,
    /// Run strictly non-interactively using flags, env vars, and defaults (suitable for Docker/systemd/CI).
    #[arg(long, conflicts_with_all = ["interactive", "flow"])]
    pub non_interactive: bool,
    /// Launch the interactive streaming SSH onboarding wizard.
    #[arg(long, conflicts_with = "non_interactive")]
    pub interactive: bool,
    /// Interactive onboarding depth (`quickstart` or `custom`; implies interactive mode).
    #[arg(long, value_enum, conflicts_with = "non_interactive")]
    pub flow: Option<InitFlow>,
    /// Overwrite an existing identity keystore and starter `config.toml` if present.
    #[arg(long)]
    pub force: bool,
    /// Optional `0600` file path receiving the one-time Recovery Key instead of printing it to stdout
    /// (also reads `OMACHINE_RECOVERY_KEY_FILE` without suppressing the interactive wizard).
    #[arg(long)]
    pub recovery_key_file: Option<PathBuf>,
}

impl InitArgs {
    /// Returns `true` when any explicit automation override flag was supplied on the command line.
    #[must_use]
    pub fn has_explicit_automation_flags(&self) -> bool {
        self.name.is_some()
            || self.handle.is_some()
            || !self.endpoints.is_empty()
            || self.force
            || self.log_file
            || self.no_log_file
            || self.bind.is_some()
            || self.storage.is_some()
            || self.workspace.is_some()
            || self.log_format.is_some()
            || self.default_model.is_some()
            || self.recovery_key_file.is_some()
    }

    /// Resolves the effective recovery-key handoff file (`--recovery-key-file` > `OMACHINE_RECOVERY_KEY_FILE`).
    #[must_use]
    pub fn resolved_recovery_key_file(&self) -> Option<PathBuf> {
        self.resolved_recovery_key_file_with(process_var)
    }

    /// Pure testable variant of [`Self::resolved_recovery_key_file`].
    #[must_use]
    pub fn resolved_recovery_key_file_with(
        &self,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Option<PathBuf> {
        self.recovery_key_file.clone().or_else(|| {
            lookup(OMACHINE_RECOVERY_KEY_FILE)
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        })
    }
}

/// Pure, UI-agnostic initialization parameters shared by both non-interactive flags and the
/// interactive streaming wizard.
///
/// Implements custom [`fmt::Debug`] so secret values in `secret_entries` are never logged.
#[derive(Clone)]
pub struct InitParams {
    /// Host root directory (`~/.o-machine-server` or `--data-dir`).
    pub data_dir: PathBuf,
    /// Output path for starter `config.toml`.
    pub config_path: PathBuf,
    /// Fully assembled starter [`DaemonConfig`] (defaults + `OMACHINE_*` env + CLI/wizard choices).
    pub config: DaemonConfig,
    /// Initial display name in `identity/identity_profile.json`.
    pub display_name: Option<String>,
    /// Initial handle/alias in `identity/identity_profile.json`.
    pub handle: Option<String>,
    /// Optional static API key entries atomically persisted to `0600 <data-dir>/secrets.env`.
    pub secret_entries: BTreeMap<String, String>,
    /// Overwrite existing keystore and `config.toml` when `true`.
    pub force: bool,
}

impl fmt::Debug for InitParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InitParams")
            .field("data_dir", &self.data_dir)
            .field("config_path", &self.config_path)
            .field("config", &self.config)
            .field("display_name", &self.display_name)
            .field("handle", &self.handle)
            .field(
                "secret_keys",
                &self.secret_entries.keys().collect::<Vec<_>>(),
            )
            .field("force", &self.force)
            .finish()
    }
}

/// Result returned by [`execute_init`].
#[derive(Debug)]
pub struct InitResult {
    /// Newly generated immutable cryptographic [`MachineId`].
    pub machine_id: MachineId,
    /// Resolved partitioned [`ServerLayout`].
    pub layout: ServerLayout,
    /// Path to starter `config.toml`.
    pub config_path: PathBuf,
    /// `true` if `config.toml` was written/overwritten, `false` if preserved untouched.
    pub config_written: bool,
    /// Path to `<data-dir>/secrets.env` (`0600`).
    pub secrets_path: PathBuf,
    /// `true` if `secrets.env` was created or updated, `false` if untouched.
    pub secrets_written: bool,
    /// One-time offline cold [`RecoveryKey`] (never persisted to server disk).
    pub recovery_key: RecoveryKey,
}

/// Deterministically selects [`OnboardingMode`] from explicit flag preference, automation args, and TTY state.
pub fn resolve_onboarding_mode(
    explicit: Option<OnboardingMode>,
    has_automation_flags: bool,
    is_tty: bool,
) -> Result<OnboardingMode> {
    match explicit {
        Some(OnboardingMode::NonInteractive) => Ok(OnboardingMode::NonInteractive),
        Some(OnboardingMode::Interactive) => {
            if !is_tty {
                return Err(ServerError::InvalidArgument(
                    "--interactive requires an interactive terminal (TTY); pass --non-interactive for scripts/containers"
                        .to_owned(),
                ));
            }
            Ok(OnboardingMode::Interactive)
        }
        None => {
            if is_tty && !has_automation_flags {
                Ok(OnboardingMode::Interactive)
            } else {
                Ok(OnboardingMode::NonInteractive)
            }
        }
    }
}

/// Formats the concise `oms serve` command hint shown after `init`, omitting
/// `--data-dir` when initialized in `default_root_dir` and `--config` when using the default
/// `<data-dir>/config.toml`.
#[must_use]
pub fn format_serve_launch_command(
    root_dir: &Path,
    config_path: &Path,
    default_root_dir: &Path,
) -> String {
    let mut cmd = String::from("oms serve");
    if normalize_lexical(root_dir) != normalize_lexical(default_root_dir) {
        cmd.push_str(" --data-dir ");
        cmd.push_str(&shell_quote_path(root_dir));
    }
    let default_config = ServerLayout::new(root_dir).default_config_path();
    if normalize_lexical(config_path) != normalize_lexical(&default_config) {
        cmd.push_str(" --config ");
        cmd.push_str(&shell_quote_path(config_path));
    }
    cmd
}

fn shell_quote_path(path: &Path) -> String {
    let raw = path.display().to_string();
    if raw.chars().any(char::is_whitespace) {
        format!("'{}'", raw.replace('\'', "'\\''"))
    } else {
        raw
    }
}

/// Builds the starter [`DaemonConfig`] for `init` by layering `Default < OMACHINE_* env < InitArgs`.
pub fn build_init_config_with_env(
    args: &InitArgs,
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<DaemonConfig> {
    let mut cfg = DaemonConfig::default();
    apply_env_overrides_from(&mut cfg, lookup)?;
    apply_init_args_overrides(&mut cfg, args)?;
    Ok(cfg)
}

/// Validates starter config & layout isolation, creates partitioned `0700` directories,
/// atomically writes starter `config.toml` and `0600 secrets.env`, and finally initializes the
/// `0600` `identity/` [`Keystore`] so a config/secrets write failure never orphans an unseen
/// one-time [`RecoveryKey`].
pub fn execute_init(mut params: InitParams, now_ms: i64) -> Result<InitResult> {
    params.config.validate()?;

    let layout = ServerLayout::from_config(&params.data_dir, &params.config)?;
    let keystore = Keystore::from_layout(&layout);
    if !params.force && keystore.is_initialized() {
        zeroize_secret_map(&mut params.secret_entries);
        return Err(ServerError::Keystore(format!(
            "identity keystore already exists at '{}' (pass --force to re-initialize)",
            keystore.identity_dir().display()
        )));
    }
    layout.ensure_directories(params.config.logging.file.enabled)?;

    let secrets_path = layout.secrets_env_path();
    let secrets_res = upsert_secrets_env_atomic(&secrets_path, &params.secret_entries);
    zeroize_secret_map(&mut params.secret_entries);
    let secrets_written = secrets_res?;

    let config_written = params
        .config
        .write_starter_atomic(&params.config_path, params.force)?;

    let (loaded, recovery_key) = keystore.init(
        now_ms,
        params.display_name,
        params.handle,
        params.config.server.advertised_endpoints.clone(),
        params.force,
    )?;

    Ok(InitResult {
        machine_id: loaded.log.machine_id,
        layout,
        config_path: params.config_path,
        config_written,
        secrets_path,
        secrets_written,
        recovery_key,
    })
}

/// Validates a `--recovery-key-file` destination path against `layout`, rejecting empty paths,
/// existing files/symlinks/directories, and any location overlapping any server layout directory
/// (`workspace`, `identity`, `data`, `secrets`, `extensions`, `backups`, `logs`) both lexically
/// and via canonicalized deepest-existing-ancestor symlink resolution.
pub fn validate_recovery_key_file_path(path: &Path, layout: &ServerLayout) -> Result<PathBuf> {
    if path.as_os_str().is_empty() {
        return Err(ServerError::Validation(
            "--recovery-key-file path must not be empty".to_owned(),
        ));
    }
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(ServerError::Validation(format!(
                "--recovery-key-file '{}' must not be a symbolic link",
                path.display()
            )));
        }
        if meta.is_dir() {
            return Err(ServerError::Validation(format!(
                "--recovery-key-file '{}' must be a file path, not an existing directory",
                path.display()
            )));
        }
        return Err(ServerError::Validation(format!(
            "--recovery-key-file '{}' already exists; choose a fresh path or remove it first",
            path.display()
        )));
    }

    let cwd = current_working_dir();
    let resolve_abs = |p: &Path| -> PathBuf {
        if p.is_absolute() {
            normalize_lexical(p)
        } else if let Some(base) = &cwd {
            normalize_lexical(&base.join(p))
        } else {
            normalize_lexical(p)
        }
    };
    let abs_target = resolve_abs(path);
    let canon_target = canonicalize_via_deepest_ancestor(&abs_target);
    let forbidden_dirs: [(&str, &Path); 7] = [
        ("agent workspace", layout.workspace_dir()),
        ("identity keystore", layout.identity_dir()),
        ("storage data", layout.storage_dir()),
        ("secrets vault", layout.secrets_dir()),
        ("extensions", layout.extensions_dir()),
        ("backups", layout.backups_dir()),
        ("logs", layout.logs_dir()),
    ];
    for (label, dir) in forbidden_dirs {
        let abs_dir = resolve_abs(dir);
        if paths_overlap(&abs_target, &abs_dir) {
            return Err(ServerError::Validation(format!(
                "--recovery-key-file '{}' must never reside inside or overlap server {label} directory '{}'",
                path.display(),
                dir.display()
            )));
        }
        let canon_dir = canonicalize_via_deepest_ancestor(&abs_dir);
        if paths_overlap(&canon_target, &canon_dir) {
            return Err(ServerError::Validation(format!(
                "--recovery-key-file '{}' resolves inside server {label} directory '{}'",
                path.display(),
                dir.display()
            )));
        }
    }
    Ok(abs_target)
}

/// Validates `path` against `layout` and writes the one-time offline [`RecoveryKey`] strictly to a
/// brand-new `0600` regular file (refusing symlinks and pre-existing files; zeroizing the buffer).
pub fn write_recovery_key_file_0600(
    path: &Path,
    layout: &ServerLayout,
    recovery_key: &RecoveryKey,
) -> Result<PathBuf> {
    let validated = validate_recovery_key_file_path(path, layout)?;
    let mut body = format!("{}\n", recovery_key.to_recovery_string());
    let write_res = write_secret_0600_create_new(&validated, body.as_bytes());
    body.zeroize();
    write_res?;
    Ok(validated)
}

/// Delivers a newly generated one-time offline [`RecoveryKey`] to `rec_path` (if provided) or
/// stdout; if writing `rec_path` fails *after* keystore creation, prints the key as an emergency
/// fallback so the operator is never permanently locked out of key rotation.
pub fn deliver_recovery_key_or_fallback(
    rec_path: Option<&Path>,
    layout: &ServerLayout,
    recovery_key: &RecoveryKey,
) -> Result<()> {
    if let Some(path) = rec_path {
        match write_recovery_key_file_0600(path, layout, recovery_key) {
            Ok(written) => {
                print_recovery_key_file_banner(&written);
                Ok(())
            }
            Err(err) => {
                eprintln!(
                    "CRITICAL: failed to write --recovery-key-file '{}': {err}\n\
                     Printing the one-time offline Recovery Key below so it is not lost:",
                    path.display()
                );
                print_recovery_key_banner(recovery_key);
                Err(err)
            }
        }
    } else {
        print_recovery_key_banner(recovery_key);
        Ok(())
    }
}

fn canonicalize_via_deepest_ancestor(abs_path: &Path) -> PathBuf {
    let mut suffix = Vec::new();
    let mut cur = abs_path;
    loop {
        if let Ok(canon) = std::fs::canonicalize(cur) {
            let mut out = canon;
            for seg in suffix.into_iter().rev() {
                out.push(seg);
            }
            return out;
        }
        let Some(name) = cur.file_name() else {
            return abs_path.to_path_buf();
        };
        suffix.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            return abs_path.to_path_buf();
        };
        cur = parent;
    }
}

fn paths_overlap(a: &Path, b: &Path) -> bool {
    a == b || a.starts_with(b) || b.starts_with(a)
}

fn zeroize_secret_map(map: &mut BTreeMap<String, String>) {
    for val in map.values_mut() {
        val.zeroize();
    }
    map.clear();
}

pub(super) async fn run_init(args: InitArgs) -> Result<()> {
    let base_config = build_init_config_with_env(&args, process_var)?;

    let explicit = if args.non_interactive {
        Some(OnboardingMode::NonInteractive)
    } else if args.interactive || args.flow.is_some() {
        Some(OnboardingMode::Interactive)
    } else {
        None
    };
    let mode = resolve_onboarding_mode(
        explicit,
        args.has_explicit_automation_flags(),
        is_interactive_tty(),
    )?;
    if mode == OnboardingMode::Interactive {
        return run_interactive_init(&args, base_config).await;
    }

    let recovery_key_file = args.resolved_recovery_key_file();
    let config_path = args
        .config
        .unwrap_or_else(|| ServerLayout::new(&args.data_dir).default_config_path());
    let pre_layout = ServerLayout::from_config(&args.data_dir, &base_config)?;
    if let Some(rec_path) = recovery_key_file.as_deref() {
        validate_recovery_key_file_path(rec_path, &pre_layout)?;
    }

    let params = InitParams {
        data_dir: args.data_dir,
        config_path,
        config: base_config,
        display_name: args.name,
        handle: args.handle,
        secret_entries: BTreeMap::new(),
        force: args.force,
    };

    let result = execute_init(params, SystemClock::new().now_ms())?;
    let color = detect_color_mode();
    let rows = vec![
        ("MachineId", result.machine_id.to_string()),
        (
            "Identity Dir",
            result.layout.identity_dir().display().to_string(),
        ),
        (
            "Workspace Dir",
            result.layout.workspace_dir().display().to_string(),
        ),
        (
            "Config",
            format!(
                "{} ({})",
                result.config_path.display(),
                if result.config_written {
                    "written"
                } else {
                    "preserved"
                }
            ),
        ),
    ];
    println!("{}", success_badge("Initialized O-Machine server.", color));
    println!("{}", render_kv_table(&rows, color));
    deliver_recovery_key_or_fallback(
        recovery_key_file.as_deref(),
        &result.layout,
        &result.recovery_key,
    )?;
    Ok(())
}

fn apply_init_args_overrides(cfg: &mut DaemonConfig, args: &InitArgs) -> Result<()> {
    if let Some(bind) = &args.bind {
        cfg.server.bind.clone_from(bind);
    }
    if let Some(storage) = &args.storage {
        cfg.storage =
            StorageSection::from_backend_name(storage).map_err(ServerError::InvalidArgument)?;
    }
    if let Some(workspace) = &args.workspace {
        cfg.workspace.dir.clone_from(workspace);
    }
    if let Some(log_format) = &args.log_format {
        cfg.logging.format = LogFormat::parse(log_format).map_err(ServerError::InvalidArgument)?;
    }
    if args.log_file {
        cfg.logging.file.enabled = true;
    } else if args.no_log_file {
        cfg.logging.file.enabled = false;
    }
    if let Some(model) = &args.default_model {
        cfg.kernel.default_model.clone_from(model);
    }
    if !args.endpoints.is_empty() {
        cfg.server.advertised_endpoints.clone_from(&args.endpoints);
    }
    Ok(())
}
