// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Operator lifecycle & diagnostics commands for `oms`:
//! - `oms backup`: online consistent `0600` `.tar.gz` snapshot (SQLite Online Backup + blobs +
//!   identity + secrets + extensions + config + SHA-256 `backup_manifest.json`).
//! - `oms restore`: exclusive-locked, manifest-verified, rollback-preserving atomic restore.
//! - `oms doctor`: strictly read-only host diagnostic suite (never creates or mutates files).

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use clap::Args;
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use host::extension::load_extension_manifest_from_dir;
use host::fs::{
    ensure_secure_dir, normalize_lexical, verify_secret_file_not_world_readable,
    verify_secret_file_permissions,
};
use host::theme::{
    error_badge, muted, render_header, render_kv_table, render_table, success_badge, warning_badge,
};
use kernel::SystemClock;
use oracle::OracleRouter;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use storage::{SecretMasterKey, TARGET_SCHEMA_VERSION, backup_sqlite_file, inspect_sqlite_db};
use tempfile::NamedTempFile;

use crate::assembly::{preflight_from_active_router, run_preflight};
use crate::config::{CliConfigOverrides, DaemonConfig, ExternalExtensionEntry, StorageSection};
use crate::env::{
    OMACHINE_CONFIG, OMACHINE_DATA_DIR, OMACHINE_SECRET_MASTER_KEY, SecretEnvOverlay,
    current_working_dir, default_data_dir, detect_color_mode, process_var,
};
use crate::error::{Result, ServerError};
use crate::keystore::{IROH_KEY_FILE, Keystore, SIGNING_KEY_FILE};
use crate::layout::{
    BLOBS_DIR_NAME, EXTENSIONS_DIR_NAME, IDENTITY_DIR_NAME, InstanceLock, InstanceLockStatus,
    SECRETS_DIR_NAME, SECRETS_ENV_FILE_NAME, SQLITE_DB_FILE_NAME, STORAGE_DIR_NAME, ServerLayout,
    VAULT_KEY_FILE_NAME, WORKSPACE_DIR_NAME,
};

/// Manifest file embedded inside every `oms backup` archive.
pub const BACKUP_MANIFEST_FILE: &str = "backup_manifest.json";
/// Current `backup_manifest.json` schema version.
pub const BACKUP_SCHEMA_VERSION: u32 = 1;

const MAX_RESTORE_ENTRIES: usize = 100_000;
const MAX_RESTORE_UNCOMPRESSED_BYTES: u64 = 10 * 1024 * 1024 * 1024; // 10 GiB
const IO_BUF_BYTES: usize = 64 * 1024;

/// CLI arguments for `oms backup`.
#[derive(Debug, Args)]
pub struct BackupArgs {
    /// Host data directory to back up.
    #[arg(long, env = OMACHINE_DATA_DIR, default_value_os_t = default_data_dir())]
    pub data_dir: PathBuf,
    /// Explicit `config.toml` path (defaults to `<data-dir>/config.toml`).
    #[arg(long, env = OMACHINE_CONFIG)]
    pub config: Option<PathBuf>,
    /// Output `.tar.gz` archive path (defaults to `<data-dir>/backups/oms-backup-<unix_ms>.tar.gz`).
    #[arg(long, short = 'o')]
    pub output: Option<PathBuf>,
    /// Also archive the cloud agent sandbox `workspace/` directory (excluded by default).
    #[arg(long)]
    pub include_workspace: bool,
}

/// CLI arguments for `oms restore`.
#[derive(Debug, Args)]
pub struct RestoreArgs {
    /// Path to a `.tar.gz` snapshot previously created by `oms backup`.
    pub archive: PathBuf,
    /// Host data directory to restore into.
    #[arg(long, env = OMACHINE_DATA_DIR, default_value_os_t = default_data_dir())]
    pub data_dir: PathBuf,
    /// Overwrite an already-initialized `<data-dir>` (preserving a rollback snapshot under `backups/`).
    #[arg(long)]
    pub force: bool,
}

/// CLI arguments for `oms doctor`.
#[derive(Debug, Args)]
pub struct DoctorArgs {
    /// Host data directory to inspect read-only.
    #[arg(long, env = OMACHINE_DATA_DIR, default_value_os_t = default_data_dir())]
    pub data_dir: PathBuf,
    /// Explicit `config.toml` path (defaults to `<data-dir>/config.toml`).
    #[arg(long, env = OMACHINE_CONFIG)]
    pub config: Option<PathBuf>,
    /// Emit machine-readable JSON instead of human tables.
    #[arg(long)]
    pub json: bool,
}

/// Single file digest entry recorded in [`BackupManifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupFileEntry {
    /// Exact regular file length in bytes.
    pub size_bytes: u64,
    /// Lowercase 64-character SHA-256 hex digest.
    pub sha256: String,
}

/// Integrity manifest embedded as `backup_manifest.json` inside every `oms backup` archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupManifest {
    /// Schema version (must equal [`BACKUP_SCHEMA_VERSION`]).
    pub schema_version: u32,
    /// UTC Unix timestamp in milliseconds when the snapshot was created.
    pub created_at_ms: i64,
    /// Verified `MachineId` string if `identity/` was initialized at backup time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
    /// Active SQLite `PRAGMA user_version` if `data/o-machine.db` was included.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sqlite_schema_version: Option<usize>,
    /// Whether `workspace/` was included in this snapshot.
    pub includes_workspace: bool,
    /// Sorted inventory of every regular file in the archive (excluding `backup_manifest.json`).
    pub files: BTreeMap<String, BackupFileEntry>,
}

/// Summary returned by [`execute_backup`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupSummary {
    /// Final written `0600` `.tar.gz` archive path.
    pub output_path: PathBuf,
    /// Archive compressed size in bytes.
    pub archive_bytes: u64,
    /// Embedded manifest written into the archive.
    pub manifest: BackupManifest,
}

/// Summary returned by [`execute_restore`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreSummary {
    /// Restored target `<data-dir>`.
    pub data_dir: PathBuf,
    /// Rollback snapshot directory created under `<data-dir>/backups/` when prior files existed.
    pub rollback_dir: Option<PathBuf>,
    /// Verified manifest extracted from the backup archive.
    pub manifest: BackupManifest,
}

pub use proto::control::{DoctorCheck, DoctorReport, DoctorStatus};

/// CLI entrypoint for `oms backup`.
pub(super) fn run_backup(args: &BackupArgs) -> Result<()> {
    let summary = execute_backup(args)?;
    let mode = detect_color_mode();
    println!("{}", success_badge("Backup snapshot completed.", mode));
    let rows = vec![
        ("Archive", summary.output_path.display().to_string()),
        ("Archive Size", format_bytes(summary.archive_bytes)),
        ("Files Included", summary.manifest.files.len().to_string()),
        (
            "MachineId",
            summary
                .manifest
                .machine_id
                .unwrap_or_else(|| "<uninitialized>".to_owned()),
        ),
        (
            "SQLite Schema",
            summary
                .manifest
                .sqlite_schema_version
                .map_or_else(|| "<none>".to_owned(), |v| format!("v{v}")),
        ),
        (
            "Workspace Included",
            summary.manifest.includes_workspace.to_string(),
        ),
    ];
    println!("{}", render_kv_table(&rows, mode));
    Ok(())
}

/// CLI entrypoint for `oms restore`.
pub(super) fn run_restore(args: &RestoreArgs) -> Result<()> {
    let summary = execute_restore(args)?;
    let mode = detect_color_mode();
    println!("{}", success_badge("Restore completed and verified.", mode));
    let mut rows = vec![
        ("Data Dir", summary.data_dir.display().to_string()),
        ("Files Restored", summary.manifest.files.len().to_string()),
        (
            "MachineId",
            summary
                .manifest
                .machine_id
                .unwrap_or_else(|| "<none>".to_owned()),
        ),
    ];
    if let Some(rollback) = summary.rollback_dir {
        rows.push(("Rollback Snapshot", rollback.display().to_string()));
    }
    println!("{}", render_kv_table(&rows, mode));
    Ok(())
}

/// CLI entrypoint for `oms doctor`.
pub(super) fn run_doctor(args: &DoctorArgs) -> Result<()> {
    let report = execute_doctor(args);
    if args.json {
        let json = serde_json::to_string_pretty(&report)
            .map_err(|err| ServerError::Config(format!("serialize doctor report: {err}")))?;
        println!("{json}");
    } else {
        print_doctor_report(&report);
    }
    if !report.overall_ok {
        return Err(ServerError::Validation(format!(
            "oms doctor found {} failing check(s)",
            report.failed
        )));
    }
    Ok(())
}

/// Creates a consistent `0600` `.tar.gz` backup snapshot of `<data-dir>` (safe while `oms serve` runs).
pub fn execute_backup(args: &BackupArgs) -> Result<BackupSummary> {
    if !args.data_dir.is_dir() {
        return Err(ServerError::Config(format!(
            "data_dir '{}' does not exist or is not a directory",
            args.data_dir.display()
        )));
    }
    let layout = resolve_layout_best_effort(&args.data_dir, args.config.as_deref());
    let now_ms = SystemClock::new().now_ms();
    let output_path = match &args.output {
        Some(path) => path.clone(),
        None => layout
            .backups_dir()
            .join(format!("oms-backup-{now_ms}.tar.gz")),
    };
    validate_backup_output_path(&output_path, &layout, args.include_workspace)?;

    let out_parent = output_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if args.output.is_none() || !out_parent.exists() {
        ensure_secure_dir(out_parent)?;
    }

    let db_staging = tempfile::tempdir()?;
    let mut files = BTreeMap::new();
    let tmp_archive = NamedTempFile::new_in(out_parent)?;
    set_file_0600(tmp_archive.as_file())?;

    let (machine_id, sqlite_schema_version) = pack_backup_archive(
        &layout,
        args,
        &tmp_archive,
        db_staging.path(),
        now_ms,
        &mut files,
    )?;

    tmp_archive
        .persist(&output_path)
        .map_err(|err| ServerError::Io(err.error))?;
    let archive_bytes = fs::metadata(&output_path)?.len();
    let manifest = BackupManifest {
        schema_version: BACKUP_SCHEMA_VERSION,
        created_at_ms: now_ms,
        machine_id,
        sqlite_schema_version,
        includes_workspace: args.include_workspace,
        files,
    };
    Ok(BackupSummary {
        output_path,
        archive_bytes,
        manifest,
    })
}

fn pack_backup_archive(
    layout: &ServerLayout,
    args: &BackupArgs,
    tmp_archive: &NamedTempFile,
    db_staging: &Path,
    now_ms: i64,
    files: &mut BTreeMap<String, BackupFileEntry>,
) -> Result<(Option<String>, Option<usize>)> {
    let encoder = GzEncoder::new(tmp_archive.as_file(), Compression::default());
    let mut tar = tar::Builder::new(encoder);
    tar.follow_symlinks(false);

    let config_src = args
        .config
        .clone()
        .unwrap_or_else(|| layout.default_config_path());
    if config_src.is_file() {
        append_file_entry(&mut tar, &config_src, "config.toml", files)?;
    }
    let secrets_env = layout.secrets_env_path();
    if secrets_env.is_file() {
        append_file_entry(&mut tar, &secrets_env, SECRETS_ENV_FILE_NAME, files)?;
    }
    append_tree_filtered(
        &mut tar,
        layout.identity_dir(),
        IDENTITY_DIR_NAME,
        files,
        |_| true,
    )?;

    let sqlite_version = append_sqlite_snapshot(&mut tar, layout, db_staging, files)?;
    append_tree_filtered(
        &mut tar,
        &layout.blobs_dir(),
        &format!("{STORAGE_DIR_NAME}/{BLOBS_DIR_NAME}"),
        files,
        |rel| !rel.starts_with(".tmp"),
    )?;
    append_tree_filtered(
        &mut tar,
        layout.secrets_dir(),
        SECRETS_DIR_NAME,
        files,
        |rel| {
            rel.file_name()
                .and_then(|n| n.to_str())
                .is_none_or(|name| !name.starts_with(".vault.tmp."))
        },
    )?;
    append_tree_filtered(
        &mut tar,
        layout.extensions_dir(),
        EXTENSIONS_DIR_NAME,
        files,
        |rel| !has_transient_extension_component(rel),
    )?;
    if args.include_workspace {
        append_tree_filtered(
            &mut tar,
            layout.workspace_dir(),
            WORKSPACE_DIR_NAME,
            files,
            |_| true,
        )?;
    }

    let machine_id = Keystore::from_layout(layout)
        .load()
        .ok()
        .map(|id| id.log.machine_id.to_string());
    let manifest = BackupManifest {
        schema_version: BACKUP_SCHEMA_VERSION,
        created_at_ms: now_ms,
        machine_id: machine_id.clone(),
        sqlite_schema_version: sqlite_version,
        includes_workspace: args.include_workspace,
        files: files.clone(),
    };
    append_manifest_entry(&mut tar, &manifest)?;
    let encoder = tar.into_inner()?;
    let file = encoder.finish()?;
    file.sync_all()?;
    Ok((machine_id, sqlite_version))
}

/// Restores a verified `oms backup` `.tar.gz` archive into `<data-dir>` under exclusive `InstanceLock`.
pub fn execute_restore(args: &RestoreArgs) -> Result<RestoreSummary> {
    if !args.archive.is_file() {
        return Err(ServerError::Config(format!(
            "backup archive '{}' does not exist or is not a file",
            args.archive.display()
        )));
    }
    let layout = ServerLayout::new(&args.data_dir);
    ensure_secure_dir(layout.root_dir())?;
    ensure_secure_dir(layout.storage_dir())?;
    ensure_secure_dir(layout.backups_dir())?;

    // Acquire exclusive instance lock BEFORE inspecting or mutating live state so no running
    // daemon can race against the restore. Keep `data/` in place so `data/oms.lock` inode stays pinned.
    let _lock = InstanceLock::acquire(&layout.instance_lock_path())?;

    let has_existing_state = layout.sqlite_db_path().exists()
        || layout.identity_dir().join(SIGNING_KEY_FILE).exists()
        || layout.default_config_path().exists()
        || layout.secrets_env_path().exists()
        || dir_has_entries(layout.secrets_dir())
        || dir_has_entries(layout.extensions_dir())
        || dir_has_entries(&layout.blobs_dir());
    if has_existing_state && !args.force {
        return Err(ServerError::Config(format!(
            "data_dir '{}' already contains live server state (pass --force to replace with rollback backup)",
            layout.root_dir().display()
        )));
    }

    let staging = tempfile::Builder::new()
        .prefix(".restore-staging-")
        .tempdir_in(layout.backups_dir())?;
    let extracted_files = extract_and_hash_backup_archive(&args.archive, staging.path())?;
    let manifest = verify_staged_backup(staging.path(), &extracted_files)?;

    let rollback_dir = if has_existing_state {
        let dir = layout
            .backups_dir()
            .join(format!("pre-restore-{}", SystemClock::new().now_ms()));
        ensure_secure_dir(&dir)?;
        Some(dir)
    } else {
        None
    };

    swap_staged_into_layout(staging.path(), &layout, &manifest, rollback_dir.as_deref())?;
    Ok(RestoreSummary {
        data_dir: layout.root_dir().to_path_buf(),
        rollback_dir,
        manifest,
    })
}

/// Live daemon context optionally injected by [`crate::host_control::HostControlService`] so
/// `host.doctor` reflects hot-managed `OracleHost` providers/routes and CLI `--external-extension`
/// bindings alongside on-disk `config.toml` validation.
#[derive(Debug, Clone)]
pub(crate) struct LiveDoctorContext {
    /// Active [`OracleRouter`] reflecting bootstrap + remotely managed providers and routes.
    pub(crate) router: Option<Arc<OracleRouter>>,
    /// Effective external sidecar entries from the running daemon (`config.toml` + CLI flags).
    pub(crate) external_extensions: Vec<ExternalExtensionEntry>,
    /// Live host-managed `self-ops` supervision status.
    pub(crate) self_ops_state: Option<crate::self_ops::SelfOpsDoctorState>,
    /// The live listener supplies relay readiness and the expected transport key.
    pub(crate) iroh: Option<crate::runtime::IrohListener>,
}

/// Runs strictly read-only host diagnostics against `<data-dir>` without mutating or creating files.
#[must_use]
pub fn execute_doctor(args: &DoctorArgs) -> DoctorReport {
    execute_doctor_with_live(args, None)
}

/// Runs strictly read-only host diagnostics, merging optional live daemon state (`OracleRouter`
/// overlays and CLI `--external-extension` bindings) when invoked via `host.doctor`.
#[must_use]
pub(crate) fn execute_doctor_with_live(
    args: &DoctorArgs,
    live: Option<&LiveDoctorContext>,
) -> DoctorReport {
    let mut checks = Vec::new();
    let (loaded_cfg, config_check) =
        check_config_readonly(&args.data_dir, args.config.as_deref(), live);
    let layout = loaded_cfg.as_ref().map_or_else(
        || ServerLayout::new(&args.data_dir),
        |cfg| {
            ServerLayout::from_config(&args.data_dir, cfg)
                .unwrap_or_else(|_| ServerLayout::new(&args.data_dir))
        },
    );

    checks.push(check_layout_permissions(&layout));
    checks.push(check_instance_lock(&layout));
    checks.push(config_check);
    checks.push(check_identity_keystore(&layout));
    checks.push(check_secrets_env(&layout));
    checks.push(check_vault_key(&layout));
    checks.push(check_sqlite_database(&layout, loaded_cfg.as_ref()));
    checks.push(check_extensions(&layout));
    checks.push(check_external_extensions(&layout, loaded_cfg.as_ref()));
    checks.push(check_self_ops(loaded_cfg.as_ref(), live));
    checks.push(check_iroh_transport(&layout, loaded_cfg.as_ref(), live));
    checks.push(check_disk_usage(&layout));

    let passed = checks
        .iter()
        .filter(|c| c.status == DoctorStatus::Pass)
        .count();
    let warned = checks
        .iter()
        .filter(|c| c.status == DoctorStatus::Warn)
        .count();
    let failed = checks
        .iter()
        .filter(|c| c.status == DoctorStatus::Fail)
        .count();
    DoctorReport {
        data_dir: args.data_dir.display().to_string(),
        overall_ok: failed == 0,
        passed,
        warned,
        failed,
        checks,
    }
}

fn resolve_layout_best_effort(data_dir: &Path, config: Option<&Path>) -> ServerLayout {
    let default_cfg = ServerLayout::new(data_dir).default_config_path();
    DaemonConfig::load_resolved(config, &default_cfg, &CliConfigOverrides::default())
        .ok()
        .and_then(|cfg| ServerLayout::from_config(data_dir, &cfg).ok())
        .unwrap_or_else(|| ServerLayout::new(data_dir))
}

fn validate_backup_output_path(
    output: &Path,
    layout: &ServerLayout,
    include_workspace: bool,
) -> Result<()> {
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
    let norm_out = resolve_abs(output);
    let mut protected: Vec<(&str, &Path)> = vec![
        ("identity", layout.identity_dir()),
        ("data", layout.storage_dir()),
        ("secrets", layout.secrets_dir()),
        ("extensions", layout.extensions_dir()),
    ];
    if include_workspace {
        protected.push(("workspace", layout.workspace_dir()));
    }
    for (label, dir) in protected {
        let norm_dir = resolve_abs(dir);
        if norm_out == norm_dir || norm_out.starts_with(&norm_dir) {
            return Err(ServerError::Validation(format!(
                "backup output '{}' must not reside inside live {label} directory '{}'",
                output.display(),
                dir.display()
            )));
        }
    }
    Ok(())
}

fn append_sqlite_snapshot<W: io::Write>(
    tar: &mut tar::Builder<W>,
    layout: &ServerLayout,
    staging_dir: &Path,
    files: &mut BTreeMap<String, BackupFileEntry>,
) -> Result<Option<usize>> {
    let db_path = layout.sqlite_db_path();
    if !db_path.is_file() {
        return Ok(None);
    }
    let snapshot_path = staging_dir.join(SQLITE_DB_FILE_NAME);
    backup_sqlite_file(&db_path, &snapshot_path)?;
    let health = inspect_sqlite_db(&snapshot_path)?;
    if !health.is_healthy() {
        return Err(ServerError::Config(format!(
            "SQLite backup snapshot failed integrity check: quick_check='{}' (schema v{})",
            health.quick_check, health.schema_version
        )));
    }
    let archive_name = format!("{STORAGE_DIR_NAME}/{SQLITE_DB_FILE_NAME}");
    append_file_entry(tar, &snapshot_path, &archive_name, files)?;
    Ok(Some(health.schema_version))
}

fn append_tree_filtered<W, F>(
    tar: &mut tar::Builder<W>,
    src_root: &Path,
    archive_prefix: &str,
    files: &mut BTreeMap<String, BackupFileEntry>,
    include: F,
) -> Result<()>
where
    W: io::Write,
    F: Fn(&Path) -> bool,
{
    if !src_root.is_dir() {
        return Ok(());
    }
    let mut stack = vec![PathBuf::new()];
    while let Some(rel_dir) = stack.pop() {
        let abs_dir = if rel_dir.as_os_str().is_empty() {
            src_root.to_path_buf()
        } else {
            src_root.join(&rel_dir)
        };
        let mut entries: Vec<fs::DirEntry> =
            fs::read_dir(&abs_dir)?.collect::<std::result::Result<Vec<_>, _>>()?;
        entries.sort_by_key(fs::DirEntry::file_name);

        for entry in entries {
            let file_type = entry.file_type()?;
            if file_type.is_symlink() {
                continue;
            }
            let rel_path = rel_dir.join(entry.file_name());
            if !include(&rel_path) {
                continue;
            }
            if file_type.is_dir() {
                stack.push(rel_path);
            } else if file_type.is_file() {
                let archive_path = format!("{archive_prefix}/{}", path_to_slash(&rel_path)?);
                append_file_entry(tar, &entry.path(), &archive_path, files)?;
            }
        }
    }
    Ok(())
}

fn append_file_entry<W: io::Write>(
    tar: &mut tar::Builder<W>,
    src_path: &Path,
    archive_path: &str,
    files: &mut BTreeMap<String, BackupFileEntry>,
) -> Result<()> {
    // Open once and seek back to 0 so concurrent atomic replacements of live files cannot cause a
    // digest/size TOCTOU mismatch between hashing and tar serialization.
    let mut file = File::open(src_path)?;
    let (size_bytes, sha256) = hash_open_file_streaming(&mut file)?;
    file.seek(SeekFrom::Start(0))?;
    let mode = archive_file_mode(src_path, archive_path)?;
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_size(size_bytes);
    header.set_mode(mode);
    header.set_mtime(0);
    header.set_cksum();

    tar.append_data(&mut header, archive_path, file.take(size_bytes))?;
    files.insert(
        archive_path.to_owned(),
        BackupFileEntry { size_bytes, sha256 },
    );
    Ok(())
}

fn append_manifest_entry<W: io::Write>(
    tar: &mut tar::Builder<W>,
    manifest: &BackupManifest,
) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(manifest)
        .map_err(|err| ServerError::Config(format!("serialize {BACKUP_MANIFEST_FILE}: {err}")))?;
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_size(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
    header.set_mode(0o600);
    header.set_mtime(0);
    header.set_cksum();
    tar.append_data(&mut header, BACKUP_MANIFEST_FILE, bytes.as_slice())?;
    Ok(())
}

fn extract_and_hash_backup_archive(
    archive_path: &Path,
    staging_dir: &Path,
) -> Result<BTreeMap<String, BackupFileEntry>> {
    let file = File::open(archive_path)?;
    let decoder = GzDecoder::new(file);
    let mut archive = tar::Archive::new(decoder);

    let mut seen: HashSet<String> = HashSet::new();
    let mut extracted = BTreeMap::new();
    let mut entry_count: usize = 0;
    let mut total_bytes: u64 = 0;

    for entry_res in archive.entries()? {
        entry_count += 1;
        if entry_count > MAX_RESTORE_ENTRIES {
            return Err(ServerError::Validation(format!(
                "backup archive exceeds maximum entry limit ({MAX_RESTORE_ENTRIES})"
            )));
        }
        let mut entry = entry_res?;
        let entry_type = entry.header().entry_type();
        if !(entry_type.is_file() || entry_type.is_dir()) {
            return Err(ServerError::Validation(
                "backup archive contains forbidden entry type (symlinks/special files rejected)"
                    .to_owned(),
            ));
        }
        let clean = clean_backup_rel_path(&entry.path()?)?;
        if clean.is_empty() {
            continue;
        }
        if !is_allowed_backup_path(&clean) {
            return Err(ServerError::Validation(format!(
                "backup archive contains disallowed path '{clean}'"
            )));
        }
        if !seen.insert(clean.clone()) {
            return Err(ServerError::Validation(format!(
                "backup archive contains duplicate path '{clean}'"
            )));
        }
        let dest = staging_dir.join(&clean);
        if entry_type.is_dir() {
            ensure_secure_dir(&dest)?;
            continue;
        }
        if let Some(parent) = dest.parent() {
            ensure_secure_dir(parent)?;
        }
        let raw_mode = entry.header().mode().unwrap_or(0o600);
        let entry_size = entry.header().size()?;
        total_bytes = total_bytes
            .checked_add(entry_size)
            .filter(|&sum| sum <= MAX_RESTORE_UNCOMPRESSED_BYTES)
            .ok_or_else(|| {
                ServerError::Validation(format!(
                    "backup archive exceeds maximum uncompressed size ({MAX_RESTORE_UNCOMPRESSED_BYTES} bytes)"
                ))
            })?;

        let file_entry = write_extracted_file(&mut entry, &dest, &clean, raw_mode)?;
        if clean != BACKUP_MANIFEST_FILE {
            extracted.insert(clean, file_entry);
        }
    }
    Ok(extracted)
}

fn write_extracted_file<R: io::Read>(
    reader: &mut R,
    dest: &Path,
    rel_key: &str,
    raw_mode: u32,
) -> Result<BackupFileEntry> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        let preserve_exec = (rel_key.starts_with("extensions/")
            || rel_key.starts_with("workspace/"))
            && (raw_mode & 0o111) != 0;
        let mode = if preserve_exec { 0o700 } else { 0o600 };
        opts.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = (rel_key, raw_mode);

    let mut out = opts.open(dest)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0_u8; IO_BUF_BYTES];
    let mut size_bytes = 0_u64;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
        size_bytes = size_bytes.saturating_add(u64::try_from(n).unwrap_or(u64::MAX));
    }
    out.sync_all()?;
    Ok(BackupFileEntry {
        size_bytes,
        sha256: format_digest(hasher.finalize().into()),
    })
}

fn verify_staged_backup(
    staging_dir: &Path,
    extracted: &BTreeMap<String, BackupFileEntry>,
) -> Result<BackupManifest> {
    let manifest_path = staging_dir.join(BACKUP_MANIFEST_FILE);
    if !manifest_path.is_file() {
        return Err(ServerError::Validation(format!(
            "backup archive is missing '{BACKUP_MANIFEST_FILE}'"
        )));
    }
    let raw = fs::read_to_string(&manifest_path)?;
    let manifest: BackupManifest = serde_json::from_str(&raw)
        .map_err(|err| ServerError::Validation(format!("invalid {BACKUP_MANIFEST_FILE}: {err}")))?;
    if manifest.schema_version != BACKUP_SCHEMA_VERSION {
        return Err(ServerError::Validation(format!(
            "unsupported backup schema_version {} (expected {BACKUP_SCHEMA_VERSION})",
            manifest.schema_version
        )));
    }
    if &manifest.files != extracted {
        return Err(ServerError::Validation(
            "backup archive contents or SHA-256 checksums do not match backup_manifest.json"
                .to_owned(),
        ));
    }

    let staged_db = staging_dir.join(STORAGE_DIR_NAME).join(SQLITE_DB_FILE_NAME);
    if staged_db.is_file() {
        let health = inspect_sqlite_db(&staged_db)?;
        if !health.is_healthy() {
            return Err(ServerError::Validation(format!(
                "staged SQLite database failed integrity check (quick_check='{}', schema v{}, supported v{})",
                health.quick_check, health.schema_version, health.target_schema_version
            )));
        }
    }
    let staged_identity = staging_dir.join(IDENTITY_DIR_NAME);
    if staged_identity.join(SIGNING_KEY_FILE).is_file() {
        let _ = Keystore::new(&staged_identity).load()?;
    }
    let staged_secrets_env = staging_dir.join(SECRETS_ENV_FILE_NAME);
    if staged_secrets_env.is_file() {
        let _ = SecretEnvOverlay::load(&staged_secrets_env)?;
    }
    let staged_config = staging_dir.join("config.toml");
    if staged_config.is_file() {
        let cfg = DaemonConfig::load_from_file(&staged_config)?;
        cfg.validate()?;
    }
    Ok(manifest)
}

fn swap_staged_into_layout(
    staging_dir: &Path,
    layout: &ServerLayout,
    manifest: &BackupManifest,
    rollback_dir: Option<&Path>,
) -> Result<()> {
    let mut targets: Vec<(PathBuf, PathBuf)> = vec![
        (
            staging_dir.join("config.toml"),
            layout.default_config_path(),
        ),
        (
            staging_dir.join(SECRETS_ENV_FILE_NAME),
            layout.secrets_env_path(),
        ),
        (
            staging_dir.join(IDENTITY_DIR_NAME),
            layout.identity_dir().to_path_buf(),
        ),
        (
            staging_dir.join(STORAGE_DIR_NAME).join(SQLITE_DB_FILE_NAME),
            layout.sqlite_db_path(),
        ),
        (
            staging_dir.join(STORAGE_DIR_NAME).join(BLOBS_DIR_NAME),
            layout.blobs_dir(),
        ),
        (
            staging_dir.join(SECRETS_DIR_NAME),
            layout.secrets_dir().to_path_buf(),
        ),
        (
            staging_dir.join(EXTENSIONS_DIR_NAME),
            layout.extensions_dir().to_path_buf(),
        ),
    ];
    if manifest.includes_workspace {
        targets.push((
            staging_dir.join(WORKSPACE_DIR_NAME),
            layout.workspace_dir().to_path_buf(),
        ));
    }

    let mut backed_up: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut installed: Vec<PathBuf> = Vec::new();

    let swap_result: Result<()> = (|| {
        // Stash stale WAL/SHM companions before replacing `o-machine.db` so old frames never replay.
        for suffix in ["-wal", "-shm"] {
            let mut companion = layout.sqlite_db_path().as_os_str().to_os_string();
            companion.push(suffix);
            let companion_path = PathBuf::from(companion);
            if companion_path.exists() {
                move_to_rollback_or_remove(&companion_path, rollback_dir, &mut backed_up)?;
            }
        }
        for (staged, live) in &targets {
            if live.exists() {
                move_to_rollback_or_remove(live, rollback_dir, &mut backed_up)?;
            }
            if staged.exists() {
                if let Some(parent) = live.parent() {
                    ensure_secure_dir(parent)?;
                }
                fs::rename(staged, live)?;
                installed.push(live.clone());
            }
        }
        Ok(())
    })();

    if let Err(err) = swap_result {
        for live in installed.into_iter().rev() {
            if live.is_dir() {
                let _ = fs::remove_dir_all(&live);
            } else {
                let _ = fs::remove_file(&live);
            }
        }
        for (live, backup) in backed_up.into_iter().rev() {
            let _ = fs::rename(&backup, &live);
        }
        return Err(err);
    }

    enforce_restored_permissions(layout);
    Ok(())
}

fn move_to_rollback_or_remove(
    live: &Path,
    rollback_dir: Option<&Path>,
    backed_up: &mut Vec<(PathBuf, PathBuf)>,
) -> Result<()> {
    if let Some(rb) = rollback_dir {
        let idx = backed_up.len();
        let name = live.file_name().and_then(|n| n.to_str()).unwrap_or("item");
        let dest = rb.join(format!("{idx:02}-{name}"));
        fs::rename(live, &dest)?;
        backed_up.push((live.to_path_buf(), dest));
    } else if live.is_dir() {
        fs::remove_dir_all(live)?;
    } else {
        fs::remove_file(live)?;
    }
    Ok(())
}

fn enforce_restored_permissions(layout: &ServerLayout) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        for dir in [
            layout.root_dir(),
            layout.identity_dir(),
            layout.storage_dir(),
            layout.secrets_dir(),
            layout.extensions_dir(),
            layout.workspace_dir(),
        ] {
            if dir.is_dir() {
                let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
            }
        }
        for secret_file in [
            layout.identity_dir().join(SIGNING_KEY_FILE),
            layout.vault_key_path(),
            layout.secrets_env_path(),
            layout.sqlite_db_path(),
        ] {
            if secret_file.is_file() {
                let _ = fs::set_permissions(&secret_file, fs::Permissions::from_mode(0o600));
            }
        }
    }
    #[cfg(not(unix))]
    let _ = layout;
}

fn check_layout_permissions(layout: &ServerLayout) -> DoctorCheck {
    if !layout.root_dir().exists() {
        return DoctorCheck {
            name: "layout_permissions".to_owned(),
            status: DoctorStatus::Warn,
            summary: format!(
                "data_dir '{}' does not exist yet (run 'oms init')",
                layout.root_dir().display()
            ),
            details: None,
        };
    }
    let mut bad = Vec::new();
    // Allow `root_dir` itself to be a symlink to a real 0700 directory (e.g. systemd
    // `DynamicUser=yes` + `StateDirectory=o-machine` symlinks `/var/lib/o-machine` ->
    // `/var/lib/private/o-machine`), while keeping strict non-symlink checks on subdirectories.
    if let Ok(root_meta) = fs::metadata(layout.root_dir()) {
        if root_meta.is_dir() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = root_meta.permissions().mode() & 0o777;
                if (mode & 0o077) != 0 {
                    bad.push(format!(
                        "root: mode {mode:04o} (expected 0700) on {}",
                        layout.root_dir().display()
                    ));
                }
            }
        } else {
            bad.push(format!(
                "root: not a directory ({})",
                layout.root_dir().display()
            ));
        }
    }
    for (label, dir) in [
        ("identity", layout.identity_dir()),
        ("data", layout.storage_dir()),
        ("secrets", layout.secrets_dir()),
        ("extensions", layout.extensions_dir()),
        ("workspace", layout.workspace_dir()),
    ] {
        if let Ok(meta) = fs::symlink_metadata(dir) {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                bad.push(format!("{label}: not a real directory ({})", dir.display()));
                continue;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = meta.permissions().mode() & 0o777;
                if (mode & 0o077) != 0 {
                    bad.push(format!(
                        "{label}: mode {mode:04o} (expected 0700) on {}",
                        dir.display()
                    ));
                }
            }
        }
    }
    if bad.is_empty() {
        DoctorCheck {
            name: "layout_permissions".to_owned(),
            status: DoctorStatus::Pass,
            summary: "all existing layout directories are real directories with 0700 permissions"
                .to_owned(),
            details: None,
        }
    } else {
        DoctorCheck {
            name: "layout_permissions".to_owned(),
            status: DoctorStatus::Fail,
            summary: format!("{} layout directory permission issue(s)", bad.len()),
            details: Some(bad.join("; ")),
        }
    }
}

fn check_instance_lock(layout: &ServerLayout) -> DoctorCheck {
    match InstanceLock::probe_status(&layout.instance_lock_path()) {
        Ok(InstanceLockStatus::Absent) => DoctorCheck {
            name: "instance_lock".to_owned(),
            status: DoctorStatus::Pass,
            summary: "idle (no lock file present)".to_owned(),
            details: None,
        },
        Ok(InstanceLockStatus::Unlocked) => DoctorCheck {
            name: "instance_lock".to_owned(),
            status: DoctorStatus::Pass,
            summary: "idle (lock file unlocked)".to_owned(),
            details: None,
        },
        Ok(InstanceLockStatus::Locked { holder_pid }) => DoctorCheck {
            name: "instance_lock".to_owned(),
            status: DoctorStatus::Pass,
            summary: holder_pid.map_or_else(
                || "running (exclusive lock held)".to_owned(),
                |pid| format!("running (exclusive lock held by pid={pid})"),
            ),
            details: None,
        },
        Err(err) => DoctorCheck {
            name: "instance_lock".to_owned(),
            status: DoctorStatus::Fail,
            summary: format!("failed to probe instance lock: {err}"),
            details: None,
        },
    }
}

fn check_config_readonly(
    data_dir: &Path,
    explicit_config: Option<&Path>,
    live: Option<&LiveDoctorContext>,
) -> (Option<DaemonConfig>, DoctorCheck) {
    let default_cfg = ServerLayout::new(data_dir).default_config_path();
    let mut cfg = match DaemonConfig::load_resolved(
        explicit_config,
        &default_cfg,
        &CliConfigOverrides::default(),
    ) {
        Ok(cfg) => cfg,
        Err(err) => {
            return (
                None,
                DoctorCheck {
                    name: "config".to_owned(),
                    status: DoctorStatus::Fail,
                    summary: format!("configuration invalid: {err}"),
                    details: None,
                },
            );
        }
    };
    if let Some(live_ctx) = live
        && !live_ctx.external_extensions.is_empty()
    {
        cfg.extensions
            .external
            .clone_from(&live_ctx.external_extensions);
    }
    let layout = match ServerLayout::from_config(data_dir, &cfg) {
        Ok(layout) => layout,
        Err(err) => {
            return (
                Some(cfg),
                DoctorCheck {
                    name: "config".to_owned(),
                    status: DoctorStatus::Fail,
                    summary: format!("layout isolation invalid: {err}"),
                    details: None,
                },
            );
        }
    };
    let preflight = if let Some(router) = live.and_then(|ctx| ctx.router.as_deref()) {
        Ok(preflight_from_active_router(&cfg, router))
    } else {
        run_preflight(&cfg, &layout)
    };
    match preflight {
        Ok(report) if report.warnings.is_empty() => (
            Some(cfg),
            DoctorCheck {
                name: "config".to_owned(),
                status: DoctorStatus::Pass,
                summary: format!(
                    "valid (backend={}, providers={}, routes={})",
                    report.storage_backend, report.configured_providers, report.route_aliases
                ),
                details: None,
            },
        ),
        Ok(report) => (
            Some(cfg),
            DoctorCheck {
                name: "config".to_owned(),
                status: DoctorStatus::Warn,
                summary: format!(
                    "valid with {} preflight warning(s) (backend={}, providers={})",
                    report.warnings.len(),
                    report.storage_backend,
                    report.configured_providers
                ),
                details: Some(report.warnings.join(" | ")),
            },
        ),
        Err(err) => (
            Some(cfg),
            DoctorCheck {
                name: "config".to_owned(),
                status: DoctorStatus::Fail,
                summary: format!("preflight failed: {err}"),
                details: None,
            },
        ),
    }
}

fn check_identity_keystore(layout: &ServerLayout) -> DoctorCheck {
    let ks = Keystore::from_layout(layout);
    if !ks.is_initialized() {
        return DoctorCheck {
            name: "identity_keystore".to_owned(),
            status: DoctorStatus::Warn,
            summary: "not initialized yet (run 'oms init' or first 'oms serve')".to_owned(),
            details: None,
        };
    }
    match ks.load() {
        Ok(loaded) => DoctorCheck {
            name: "identity_keystore".to_owned(),
            status: DoctorStatus::Pass,
            summary: format!(
                "verified MachineId {} (seq={}, profile v{})",
                loaded.log.machine_id,
                loaded.log.events.last().map_or(0, |e| e.seq),
                loaded.profile.profile.version
            ),
            details: None,
        },
        Err(err) => DoctorCheck {
            name: "identity_keystore".to_owned(),
            status: DoctorStatus::Fail,
            summary: format!("identity keystore verification failed: {err}"),
            details: None,
        },
    }
}

fn check_secrets_env(layout: &ServerLayout) -> DoctorCheck {
    let path = layout.secrets_env_path();
    if !path.exists() {
        return DoctorCheck {
            name: "secrets_env".to_owned(),
            status: DoctorStatus::Pass,
            summary: "absent (using ambient process env only)".to_owned(),
            details: None,
        };
    }
    if let Err(err) = verify_secret_file_permissions(&path) {
        return DoctorCheck {
            name: "secrets_env".to_owned(),
            status: DoctorStatus::Fail,
            summary: format!("insecure permissions: {err}"),
            details: None,
        };
    }
    match SecretEnvOverlay::load(&path) {
        Ok(overlay) => DoctorCheck {
            name: "secrets_env".to_owned(),
            status: DoctorStatus::Pass,
            summary: format!("valid 0600 ({} key(s))", overlay.file_keys().len()),
            details: None,
        },
        Err(err) => DoctorCheck {
            name: "secrets_env".to_owned(),
            status: DoctorStatus::Fail,
            summary: format!("parse failed: {err}"),
            details: None,
        },
    }
}

fn check_vault_key(layout: &ServerLayout) -> DoctorCheck {
    let has_vaults = fs::read_dir(layout.secrets_dir()).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|e| e.path().extension().and_then(|s| s.to_str()) == Some("vault"))
    });

    // Mirror `runtime::resolve_secret_master_key`: check `secrets.env > ambient process env`.
    let resolved_master = SecretEnvOverlay::load(&layout.secrets_env_path())
        .ok()
        .and_then(|overlay| overlay.get(OMACHINE_SECRET_MASTER_KEY))
        .or_else(|| process_var(OMACHINE_SECRET_MASTER_KEY).filter(|raw| !raw.trim().is_empty()));
    if let Some(env_raw) = resolved_master {
        return match SecretMasterKey::parse_encoded(&env_raw) {
            Ok(_) => DoctorCheck {
                name: "vault_key".to_owned(),
                status: DoctorStatus::Pass,
                summary: format!("valid via {OMACHINE_SECRET_MASTER_KEY}"),
                details: None,
            },
            Err(err) => DoctorCheck {
                name: "vault_key".to_owned(),
                status: DoctorStatus::Fail,
                summary: format!("invalid {OMACHINE_SECRET_MASTER_KEY}: {err}"),
                details: None,
            },
        };
    }

    match SecretMasterKey::load_file_readonly(&layout.vault_key_path()) {
        Ok(Some(_)) => DoctorCheck {
            name: "vault_key".to_owned(),
            status: DoctorStatus::Pass,
            summary: format!("valid 0600 ({VAULT_KEY_FILE_NAME})"),
            details: None,
        },
        Ok(None) if has_vaults => DoctorCheck {
            name: "vault_key".to_owned(),
            status: DoctorStatus::Fail,
            summary: "encrypted .vault files exist under secrets/ but vault.key and OMACHINE_SECRET_MASTER_KEY are both missing".to_owned(),
            details: None,
        },
        Ok(None) => DoctorCheck {
            name: "vault_key".to_owned(),
            status: DoctorStatus::Pass,
            summary: "not yet initialized (created automatically on first serve)".to_owned(),
            details: None,
        },
        Err(err) => DoctorCheck {
            name: "vault_key".to_owned(),
            status: DoctorStatus::Fail,
            summary: format!("vault.key invalid: {err}"),
            details: None,
        },
    }
}

fn check_sqlite_database(layout: &ServerLayout, cfg: Option<&DaemonConfig>) -> DoctorCheck {
    if matches!(cfg.map(|c| &c.storage), Some(StorageSection::InMemory {})) {
        return DoctorCheck {
            name: "sqlite_database".to_owned(),
            status: DoctorStatus::Pass,
            summary: "skipped (storage.backend = in_memory)".to_owned(),
            details: None,
        };
    }
    let db_path = layout.sqlite_db_path();
    if !db_path.exists() {
        return DoctorCheck {
            name: "sqlite_database".to_owned(),
            status: DoctorStatus::Warn,
            summary: "database not initialized yet (created on first serve)".to_owned(),
            details: None,
        };
    }
    match inspect_sqlite_db(&db_path) {
        Ok(health) if !health.is_healthy() => DoctorCheck {
            name: "sqlite_database".to_owned(),
            status: DoctorStatus::Fail,
            summary: format!(
                "unhealthy: quick_check='{}', schema v{} (supported v{})",
                health.quick_check, health.schema_version, health.target_schema_version
            ),
            details: None,
        },
        Ok(health) if health.schema_version < TARGET_SCHEMA_VERSION => DoctorCheck {
            name: "sqlite_database".to_owned(),
            status: DoctorStatus::Warn,
            summary: format!(
                "ok, migration pending v{} -> v{} (mode={}, db={}, wal={})",
                health.schema_version,
                health.target_schema_version,
                health.journal_mode,
                format_bytes(health.db_bytes),
                format_bytes(health.wal_bytes)
            ),
            details: None,
        },
        Ok(health) => DoctorCheck {
            name: "sqlite_database".to_owned(),
            status: DoctorStatus::Pass,
            summary: format!(
                "quick_check=ok, schema v{}, mode={}, db={}, wal={}",
                health.schema_version,
                health.journal_mode,
                format_bytes(health.db_bytes),
                format_bytes(health.wal_bytes)
            ),
            details: None,
        },
        Err(err) => DoctorCheck {
            name: "sqlite_database".to_owned(),
            status: DoctorStatus::Fail,
            summary: format!("read-only inspection failed: {err}"),
            details: None,
        },
    }
}

fn check_extensions(layout: &ServerLayout) -> DoctorCheck {
    let root = layout.extensions_dir();
    if !root.is_dir() {
        return DoctorCheck {
            name: "extensions".to_owned(),
            status: DoctorStatus::Pass,
            summary: "0 installed".to_owned(),
            details: None,
        };
    }
    let Ok(entries) = fs::read_dir(root) else {
        return DoctorCheck {
            name: "extensions".to_owned(),
            status: DoctorStatus::Fail,
            summary: format!("cannot read extensions directory '{}'", root.display()),
            details: None,
        };
    };
    let mut valid_count = 0_usize;
    let mut warnings = Vec::new();
    let mut failures = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(".staging-") || name.starts_with(".rollback-") {
            warnings.push(format!(
                "crash artifact '{name}' (reconciled on next serve)"
            ));
            continue;
        }
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        match load_extension_manifest_from_dir(&path) {
            Ok(_) => valid_count += 1,
            Err(err) => failures.push(format!("{name}: {err}")),
        }
    }
    if !failures.is_empty() {
        DoctorCheck {
            name: "extensions".to_owned(),
            status: DoctorStatus::Fail,
            summary: format!("{} invalid extension manifest(s)", failures.len()),
            details: Some(failures.join("; ")),
        }
    } else if !warnings.is_empty() {
        DoctorCheck {
            name: "extensions".to_owned(),
            status: DoctorStatus::Warn,
            summary: format!(
                "{valid_count} installed, {} transient artifact(s)",
                warnings.len()
            ),
            details: Some(warnings.join("; ")),
        }
    } else {
        DoctorCheck {
            name: "extensions".to_owned(),
            status: DoctorStatus::Pass,
            summary: format!("{valid_count} installed and valid"),
            details: None,
        }
    }
}

fn check_external_extensions(layout: &ServerLayout, cfg: Option<&DaemonConfig>) -> DoctorCheck {
    let Some(entries) = cfg.map(|c| &c.extensions.external) else {
        return DoctorCheck {
            name: "external_extensions".to_owned(),
            status: DoctorStatus::Pass,
            summary: "skipped (config not loaded)".to_owned(),
            details: None,
        };
    };
    if entries.is_empty() {
        return DoctorCheck {
            name: "external_extensions".to_owned(),
            status: DoctorStatus::Pass,
            summary: "none configured".to_owned(),
            details: None,
        };
    }
    let mut bad = Vec::new();
    let mut group_notes = Vec::new();
    let mut seen_ids = std::collections::BTreeSet::new();
    for (idx, entry) in entries.iter().enumerate() {
        let ext_label = match crate::runtime::resolve_external_extension_permissions(entry) {
            Ok(perms) => {
                let id = perms.extension_id;
                if !seen_ids.insert(id.clone()) {
                    bad.push(format!(
                        "ext:{id}: duplicate resolved extension_id in extensions.external"
                    ));
                }
                let local_bundle = layout.extensions_dir().join(id.as_str()).join("bundle");
                if local_bundle.is_dir() {
                    bad.push(format!(
                        "ext:{id}: collides with locally installed extension at '{}'",
                        local_bundle.display()
                    ));
                }
                id.source_id().to_string()
            }
            Err(err) => {
                bad.push(format!("external[{idx}]: {err}"));
                format!("external[{idx}]")
            }
        };
        match verify_secret_file_not_world_readable(&entry.token_file) {
            Ok(true) => group_notes.push(format!(
                "{ext_label} ({} group-readable)",
                entry.token_file.display()
            )),
            Ok(false) => {}
            Err(err) => bad.push(format!(
                "{ext_label} ({}): {err}",
                entry.token_file.display()
            )),
        }
    }
    if bad.is_empty() {
        DoctorCheck {
            name: "external_extensions".to_owned(),
            status: DoctorStatus::Pass,
            summary: format!("{} configured and verified", entries.len()),
            details: (!group_notes.is_empty()).then(|| group_notes.join("; ")),
        }
    } else {
        DoctorCheck {
            name: "external_extensions".to_owned(),
            status: DoctorStatus::Fail,
            summary: format!("{} invalid external extension binding(s)", bad.len()),
            details: Some(bad.join("; ")),
        }
    }
}

fn check_self_ops(cfg: Option<&DaemonConfig>, live: Option<&LiveDoctorContext>) -> DoctorCheck {
    use crate::self_ops::SelfOpsDoctorState;

    if let Some(state) = live.and_then(|l| l.self_ops_state.as_ref()) {
        return match state {
            SelfOpsDoctorState::Disabled => DoctorCheck {
                name: "self_ops".to_owned(),
                status: DoctorStatus::Pass,
                summary: "disabled by configuration".to_owned(),
                details: None,
            },
            SelfOpsDoctorState::Active { ops_bin, om_bin } => DoctorCheck {
                name: "self_ops".to_owned(),
                status: DoctorStatus::Pass,
                summary: format!(
                    "active (ext:ops supervised via '{}' + '{}')",
                    ops_bin.display(),
                    om_bin.display()
                ),
                details: None,
            },
            SelfOpsDoctorState::Unavailable { reason } => DoctorCheck {
                name: "self_ops".to_owned(),
                status: DoctorStatus::Warn,
                summary: reason.clone(),
                details: None,
            },
        };
    }

    let Some(self_ops) = cfg.map(|c| &c.self_ops) else {
        return DoctorCheck {
            name: "self_ops".to_owned(),
            status: DoctorStatus::Pass,
            summary: "skipped (config not loaded)".to_owned(),
            details: None,
        };
    };
    if !self_ops.enabled {
        return DoctorCheck {
            name: "self_ops".to_owned(),
            status: DoctorStatus::Pass,
            summary: "disabled by configuration".to_owned(),
            details: None,
        };
    }

    for (label, explicit) in [
        ("self_ops.ops_bin", self_ops.ops_bin.as_ref()),
        ("self_ops.om_bin", self_ops.om_bin.as_ref()),
    ] {
        if let Some(path) = explicit
            && !path.is_file()
        {
            return DoctorCheck {
                name: "self_ops".to_owned(),
                status: DoctorStatus::Fail,
                summary: format!("configured {label} '{}' not found", path.display()),
                details: None,
            };
        }
    }

    let ops_name = if cfg!(windows) {
        "oms-ext-ops.exe"
    } else {
        "oms-ext-ops"
    };
    let om_name = if cfg!(windows) { "om.exe" } else { "om" };
    let sibling_dir = crate::env::current_exe_dir();
    let ops_ok = self_ops.ops_bin.is_some()
        || sibling_dir
            .as_deref()
            .is_some_and(|d| d.join(ops_name).is_file());
    let om_ok = self_ops.om_bin.is_some()
        || sibling_dir
            .as_deref()
            .is_some_and(|d| d.join(om_name).is_file());

    if ops_ok && om_ok {
        DoctorCheck {
            name: "self_ops".to_owned(),
            status: DoctorStatus::Pass,
            summary: "enabled (co-located oms-ext-ops and om binaries present)".to_owned(),
            details: None,
        }
    } else {
        DoctorCheck {
            name: "self_ops".to_owned(),
            status: DoctorStatus::Warn,
            summary: "enabled, but co-located oms-ext-ops / om binaries were not found next to oms"
                .to_owned(),
            details: None,
        }
    }
}

fn check_iroh_transport(
    layout: &ServerLayout,
    cfg: Option<&DaemonConfig>,
    live: Option<&LiveDoctorContext>,
) -> DoctorCheck {
    if let Some(live) = live {
        let (status, summary) = match &live.iroh {
            None => (
                DoctorStatus::Pass,
                "disabled in the running server".to_owned(),
            ),
            Some(listener) => check_live_iroh(layout, listener),
        };
        return DoctorCheck {
            name: "iroh_transport".to_owned(),
            status,
            summary,
            details: None,
        };
    }
    let Some(iroh) = cfg.map(|c| &c.server.iroh) else {
        return DoctorCheck {
            name: "iroh_transport".to_owned(),
            status: DoctorStatus::Pass,
            summary: "skipped (config not loaded)".to_owned(),
            details: None,
        };
    };
    if !iroh.enabled {
        return DoctorCheck {
            name: "iroh_transport".to_owned(),
            status: DoctorStatus::Pass,
            summary: "disabled by configuration".to_owned(),
            details: None,
        };
    }
    let keystore = Keystore::from_layout(layout);
    match keystore.load_iroh_key_readonly() {
        Ok(Some(_)) => DoctorCheck {
            name: "iroh_transport".to_owned(),
            status: DoctorStatus::Pass,
            summary: format!(
                "enabled (relay_mode={}, valid 0600 {IROH_KEY_FILE})",
                iroh.relay_mode
            ),
            details: None,
        },
        Ok(None) => DoctorCheck {
            name: "iroh_transport".to_owned(),
            status: DoctorStatus::Pass,
            summary: format!(
                "enabled (relay_mode={}, {IROH_KEY_FILE} created on first serve)",
                iroh.relay_mode
            ),
            details: None,
        },
        Err(err) => DoctorCheck {
            name: "iroh_transport".to_owned(),
            status: DoctorStatus::Fail,
            summary: format!("{IROH_KEY_FILE} invalid: {err}"),
            details: None,
        },
    }
}

fn check_live_iroh(
    layout: &ServerLayout,
    listener: &crate::runtime::IrohListener,
) -> (DoctorStatus, String) {
    let key = match Keystore::from_layout(layout).load_iroh_key_readonly() {
        Ok(Some(key)) => key,
        Ok(None) => return (DoctorStatus::Fail, format!("{IROH_KEY_FILE} is missing")),
        Err(err) => {
            return (
                DoctorStatus::Fail,
                format!("{IROH_KEY_FILE} invalid: {err}"),
            );
        }
    };
    if !listener.matches_key(&key) {
        return (
            DoctorStatus::Fail,
            format!("{IROH_KEY_FILE} differs from the active key"),
        );
    }
    if listener.is_closed() {
        return (DoctorStatus::Fail, "Iroh listener closed".to_owned());
    }
    let mode = listener.relay_mode;
    match listener.pairing_uri() {
        Ok(Some(uri)) => (
            DoctorStatus::Pass,
            format!("active ({uri}, relay_mode={mode}, valid 0600 {IROH_KEY_FILE})"),
        ),
        Ok(None) => (
            DoctorStatus::Warn,
            format!(
                "listening without a connected relay or public discovery (relay_mode={mode}, valid 0600 {IROH_KEY_FILE})"
            ),
        ),
        Err(err) => (
            DoctorStatus::Fail,
            format!("invalid Iroh relay address: {err}"),
        ),
    }
}

fn check_disk_usage(layout: &ServerLayout) -> DoctorCheck {
    let data_bytes = dir_size_bytes(layout.storage_dir());
    let ext_bytes = dir_size_bytes(layout.extensions_dir());
    let backup_bytes = dir_size_bytes(layout.backups_dir());
    let log_bytes = dir_size_bytes(layout.logs_dir());
    let total = data_bytes
        .saturating_add(ext_bytes)
        .saturating_add(backup_bytes)
        .saturating_add(log_bytes);
    DoctorCheck {
        name: "disk_usage".to_owned(),
        status: DoctorStatus::Pass,
        summary: format!(
            "total={} (data={}, extensions={}, backups={}, logs={})",
            format_bytes(total),
            format_bytes(data_bytes),
            format_bytes(ext_bytes),
            format_bytes(backup_bytes),
            format_bytes(log_bytes)
        ),
        details: None,
    }
}

fn print_doctor_report(report: &DoctorReport) {
    let mode = detect_color_mode();
    println!("{}", render_header("O-Machine Doctor", mode));
    let rows: Vec<Vec<String>> = report
        .checks
        .iter()
        .map(|check| {
            let badge = match check.status {
                DoctorStatus::Pass => success_badge("PASS", mode),
                DoctorStatus::Warn => warning_badge("WARN", mode),
                DoctorStatus::Fail => error_badge("FAIL", mode),
            };
            let msg = match &check.details {
                Some(detail) => format!("{} ({detail})", check.summary),
                None => check.summary.clone(),
            };
            vec![badge, check.name.clone(), msg]
        })
        .collect();
    println!(
        "{}",
        render_table(&["Status", "Check", "Summary"], &rows, &[2], mode)
    );
    println!(
        "{}",
        muted(
            &format!(
                "Summary: {} passed · {} warnings · {} failed (data_dir={})",
                report.passed, report.warned, report.failed, report.data_dir
            ),
            mode
        )
    );
}

fn has_transient_extension_component(rel: &Path) -> bool {
    rel.components().any(|c| {
        matches!(c, Component::Normal(seg) if {
            let s = seg.to_string_lossy();
            s.starts_with(".staging-") || s.starts_with(".rollback-")
        })
    })
}

fn clean_backup_rel_path(path: &Path) -> Result<String> {
    let mut parts = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => {
                let s = seg.to_str().ok_or_else(|| {
                    ServerError::Validation(
                        "backup archive path contains non-UTF-8 segment".to_owned(),
                    )
                })?;
                if s.is_empty() || s.contains('\\') || s.contains('\0') {
                    return Err(ServerError::Validation(format!(
                        "backup archive contains unsafe path segment '{s}'"
                    )));
                }
                parts.push(s);
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ServerError::Validation(format!(
                    "backup archive contains disallowed traversal or absolute path '{}'",
                    path.display()
                )));
            }
        }
    }
    Ok(parts.join("/"))
}

fn is_allowed_backup_path(clean: &str) -> bool {
    matches!(
        clean,
        BACKUP_MANIFEST_FILE | "config.toml" | SECRETS_ENV_FILE_NAME
    ) || clean == format!("{STORAGE_DIR_NAME}/{SQLITE_DB_FILE_NAME}")
        || clean == IDENTITY_DIR_NAME
        || clean.starts_with(&format!("{IDENTITY_DIR_NAME}/"))
        || clean == STORAGE_DIR_NAME
        || clean == format!("{STORAGE_DIR_NAME}/{BLOBS_DIR_NAME}")
        || clean.starts_with(&format!("{STORAGE_DIR_NAME}/{BLOBS_DIR_NAME}/"))
        || clean == SECRETS_DIR_NAME
        || clean.starts_with(&format!("{SECRETS_DIR_NAME}/"))
        || clean == EXTENSIONS_DIR_NAME
        || clean.starts_with(&format!("{EXTENSIONS_DIR_NAME}/"))
        || clean == WORKSPACE_DIR_NAME
        || clean.starts_with(&format!("{WORKSPACE_DIR_NAME}/"))
}

fn path_to_slash(path: &Path) -> Result<String> {
    let mut parts = Vec::new();
    for comp in path.components() {
        if let Component::Normal(seg) = comp {
            let s = seg.to_str().ok_or_else(|| {
                ServerError::Config(format!("non-UTF-8 filename under '{}'", path.display()))
            })?;
            parts.push(s);
        }
    }
    Ok(parts.join("/"))
}

fn dir_has_entries(path: &Path) -> bool {
    fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_some())
}

fn hash_open_file_streaming(file: &mut File) -> Result<(u64, String)> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0_u8; IO_BUF_BYTES];
    let mut total = 0_u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total.saturating_add(u64::try_from(n).unwrap_or(u64::MAX));
    }
    Ok((total, format_digest(hasher.finalize().into())))
}

fn format_digest(digest: [u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for b in digest {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn archive_file_mode(src_path: &Path, archive_path: &str) -> Result<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(src_path)?.permissions().mode() & 0o777;
        let allow_exec =
            archive_path.starts_with("extensions/") || archive_path.starts_with("workspace/");
        Ok(if allow_exec && (mode & 0o111) != 0 {
            0o700
        } else {
            0o600
        })
    }
    #[cfg(not(unix))]
    {
        let _ = (src_path, archive_path);
        Ok(0o600)
    }
}

fn set_file_0600(file: &File) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = file;
    Ok(())
}

fn dir_size_bytes(root: &Path) -> u64 {
    if !root.is_dir() {
        return 0;
    }
    let mut total = 0_u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                stack.push(entry.path());
            } else if ft.is_file()
                && let Ok(meta) = entry.metadata()
            {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

fn format_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * 1024 * 1024;
    if bytes >= GIB {
        let whole = bytes / GIB;
        let frac = ((bytes % GIB).saturating_mul(100)) / GIB;
        format!("{whole}.{frac:02} GiB")
    } else if bytes >= MIB {
        let whole = bytes / MIB;
        let frac = ((bytes % MIB).saturating_mul(100)) / MIB;
        format!("{whole}.{frac:02} MiB")
    } else if bytes >= KIB {
        let whole = bytes / KIB;
        let frac = ((bytes % KIB).saturating_mul(10)) / KIB;
        format!("{whole}.{frac} KiB")
    } else {
        format!("{bytes} B")
    }
}
