// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Sensitivity- and lifecycle-partitioned host directory layout (`ServerLayout`) with strict
//! isolation between cryptographic secrets (`identity/`) and the cloud agent working root
//! (`workspace/`).

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use host::fs::{ensure_secure_dir, normalize_lexical};

use crate::config::{CONFIG_FILE_NAME, DaemonConfig};
use crate::error::{Result, ServerError};

/// Subdirectory holding the `0600 signing.key`, `0600 vault.key`, `identity_log.json`, and `identity_profile.json`.
pub const IDENTITY_DIR_NAME: &str = "identity";
/// Independent `0600` 256-bit master encryption key file protecting `FsSecretStore` vaults.
pub const VAULT_KEY_FILE_NAME: &str = "vault.key";
/// Subdirectory holding persistent storage driver files (`o-machine.db`, `blobs/`, and `oms.lock`).
pub const STORAGE_DIR_NAME: &str = "data";
/// Canonical SQLite WAL database filename inside `<root_dir>/data/`.
pub const SQLITE_DB_FILE_NAME: &str = "o-machine.db";
/// Canonical content-addressed blob payload directory inside `<root_dir>/data/`.
pub const BLOBS_DIR_NAME: &str = "blobs";
/// Canonical exclusive process lock filename inside `<root_dir>/data/`.
pub const INSTANCE_LOCK_FILE_NAME: &str = "oms.lock";
/// Default subdirectory holding consistent pre-migration backups and operator snapshots.
pub const BACKUPS_DIR_NAME: &str = "backups";
/// Default subdirectory holding optional rotating daemon log files.
pub const LOGS_DIR_NAME: &str = "logs";
/// Default subdirectory holding the sandboxed cloud agent workspace.
pub const WORKSPACE_DIR_NAME: &str = "workspace";
/// Default subdirectory holding `0600` host-managed extension secrets (`FsSecretStore`).
pub const SECRETS_DIR_NAME: &str = "secrets";
/// Default subdirectory holding installed out-of-process extensions (`<id>/extension.toml`, `bundle/`, `data/`).
pub const EXTENSIONS_DIR_NAME: &str = "extensions";
/// Default subdirectory holding host-managed `self-ops` isolated CLI state (`<root_dir>/self-ops/cli`).
pub const SELF_OPS_DIR_NAME: &str = "self-ops";
/// Canonical extension trust ring & registry watermark file inside `<root_dir>/extensions/`.
pub const EXTENSION_TRUST_FILE_NAME: &str = "trust.json";
/// Optional `0600` dotenv file holding operator/wizard-persisted static provider API keys.
pub const SECRETS_ENV_FILE_NAME: &str = "secrets.env";

/// Partitioned filesystem layout rooted at a server's `data_dir` (default `~/.o-machine-server`).
///
/// ```text
/// <root_dir>/               (0700)
/// ├── config.toml           Operator-owned non-secret configuration
/// ├── secrets.env           (0600) Optional static provider API keys (secrets.env > Process Env)
/// ├── identity/             (0700) Pure KERI cryptographic root (0600 signing.key, log, profile)
/// ├── data/                 (0700) Persistence backend storage root
/// ├── secrets/              (0700) 0600 host-managed per-extension secret vault (`FsSecretStore`)
/// ├── extensions/           (0700) Hot-pluggable out-of-process extensions (`<id>/`)
/// ├── backups/              (0700) Lazy consistent pre-migration hot backups & config snapshots
/// ├── logs/                 (0700) Optional rolling daemon logs
/// └── workspace/            (0700) Sandboxed cloud agent working root
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerLayout {
    root: PathBuf,
    identity: PathBuf,
    storage: PathBuf,
    secrets: PathBuf,
    extensions: PathBuf,
    self_ops: PathBuf,
    backups: PathBuf,
    logs: PathBuf,
    workspace: PathBuf,
}

impl ServerLayout {
    /// Creates a default [`ServerLayout`] rooted at `root_dir` using standard subdirectory names.
    #[must_use]
    pub fn new(root_dir: impl Into<PathBuf>) -> Self {
        let root = root_dir.into();
        let identity = root.join(IDENTITY_DIR_NAME);
        let storage = root.join(STORAGE_DIR_NAME);
        let secrets = root.join(SECRETS_DIR_NAME);
        let extensions = root.join(EXTENSIONS_DIR_NAME);
        let self_ops = root.join(SELF_OPS_DIR_NAME);
        let backups = root.join(BACKUPS_DIR_NAME);
        let logs = root.join(LOGS_DIR_NAME);
        let workspace = root.join(WORKSPACE_DIR_NAME);
        Self {
            root,
            identity,
            storage,
            secrets,
            extensions,
            self_ops,
            backups,
            logs,
            workspace,
        }
    }

    /// Resolves a [`ServerLayout`] from `root_dir` and `config`, enforcing that `workspace_dir`
    /// never overlaps `root_dir`, `identity/`, `data/`, `secrets/`, `extensions/`, `backups/`, or `logs/`.
    pub fn from_config(root_dir: impl Into<PathBuf>, config: &DaemonConfig) -> Result<Self> {
        let root = root_dir.into();
        let identity = root.join(IDENTITY_DIR_NAME);
        let storage = root.join(STORAGE_DIR_NAME);
        let secrets = root.join(SECRETS_DIR_NAME);
        let extensions = root.join(EXTENSIONS_DIR_NAME);
        let self_ops = root.join(SELF_OPS_DIR_NAME);
        let backups = root.join(BACKUPS_DIR_NAME);
        let logs = match &config.logging.file.dir {
            Some(custom) => resolve_under_root(&root, custom),
            None => root.join(LOGS_DIR_NAME),
        };
        let workspace = resolve_under_root(&root, &config.workspace.dir);

        validate_workspace_isolation(
            &root,
            &[
                ("identity", &identity),
                ("storage data", &storage),
                ("secrets vault", &secrets),
                ("extensions", &extensions),
                ("self-ops", &self_ops),
                ("backups", &backups),
                ("logs", &logs),
            ],
            &workspace,
        )?;

        Ok(Self {
            root,
            identity,
            storage,
            secrets,
            extensions,
            self_ops,
            backups,
            logs,
            workspace,
        })
    }

    /// Root server directory (`~/.o-machine-server` or `--data-dir`).
    #[inline]
    #[must_use]
    pub fn root_dir(&self) -> &Path {
        &self.root
    }

    /// Default path to `config.toml` (`<root_dir>/config.toml`).
    #[must_use]
    pub fn default_config_path(&self) -> PathBuf {
        self.root.join(CONFIG_FILE_NAME)
    }

    /// Path to the optional `0600` static credential dotenv file (`<root_dir>/secrets.env`).
    #[must_use]
    pub fn secrets_env_path(&self) -> PathBuf {
        self.root.join(SECRETS_ENV_FILE_NAME)
    }

    /// High-sensitivity identity directory (`<root_dir>/identity`).
    #[inline]
    #[must_use]
    pub fn identity_dir(&self) -> &Path {
        &self.identity
    }

    /// Persistent storage directory (`<root_dir>/data`).
    #[inline]
    #[must_use]
    pub fn storage_dir(&self) -> &Path {
        &self.storage
    }

    /// Independent `0600` 256-bit master key file protecting `FsSecretStore` (`<root_dir>/identity/vault.key`).
    #[must_use]
    pub fn vault_key_path(&self) -> PathBuf {
        self.identity.join(VAULT_KEY_FILE_NAME)
    }

    /// Durable SQLite WAL database path (`<root_dir>/data/o-machine.db`).
    #[must_use]
    pub fn sqlite_db_path(&self) -> PathBuf {
        self.storage.join(SQLITE_DB_FILE_NAME)
    }

    /// Durable content-addressed blob payload directory (`<root_dir>/data/blobs`).
    #[must_use]
    pub fn blobs_dir(&self) -> PathBuf {
        self.storage.join(BLOBS_DIR_NAME)
    }

    /// Exclusive single-instance daemon lock path (`<root_dir>/data/oms.lock`).
    #[must_use]
    pub fn instance_lock_path(&self) -> PathBuf {
        self.storage.join(INSTANCE_LOCK_FILE_NAME)
    }

    /// High-sensitivity `0700` host-managed extension secret vault directory (`<root_dir>/secrets`).
    #[inline]
    #[must_use]
    pub fn secrets_dir(&self) -> &Path {
        &self.secrets
    }

    /// Hot-pluggable out-of-process extension root directory (`<root_dir>/extensions`).
    #[inline]
    #[must_use]
    pub fn extensions_dir(&self) -> &Path {
        &self.extensions
    }

    /// Private isolated `OMACHINE_CLI_DIR` root for host-managed `self-ops` (`<root_dir>/self-ops/cli`).
    #[must_use]
    pub fn self_ops_cli_dir(&self) -> PathBuf {
        self.self_ops.join("cli")
    }

    /// Host extension Ed25519 trust ring and registry sequence watermark file
    /// (`<root_dir>/extensions/trust.json`).
    #[must_use]
    pub fn extension_trust_path(&self) -> PathBuf {
        self.extensions.join(EXTENSION_TRUST_FILE_NAME)
    }

    /// Host auto-maintained reproducible extension lockfile
    /// (`<root_dir>/extensions/extensions.lock`).
    #[must_use]
    pub fn extension_lockfile_path(&self) -> PathBuf {
        self.extensions.join(proto::EXTENSION_LOCKFILE_NAME)
    }

    /// Lazily created directory holding consistent pre-migration hot backups (`<root_dir>/backups`).
    #[inline]
    #[must_use]
    pub fn backups_dir(&self) -> &Path {
        &self.backups
    }

    /// Rolling log output directory (`<root_dir>/logs` or `[logging.file].dir`).
    #[inline]
    #[must_use]
    pub fn logs_dir(&self) -> &Path {
        &self.logs
    }

    /// Sandboxed cloud agent workspace directory (`<root_dir>/workspace` or `[workspace].dir`).
    #[inline]
    #[must_use]
    pub fn workspace_dir(&self) -> &Path {
        &self.workspace
    }

    /// Ensures the partitioned directory tree exists with strict `0700` Unix permissions.
    pub fn ensure_directories(&self, create_logs: bool) -> Result<()> {
        ensure_secure_dir(&self.root)?;
        ensure_secure_dir(&self.identity)?;
        ensure_secure_dir(&self.storage)?;
        ensure_secure_dir(&self.secrets)?;
        ensure_secure_dir(&self.extensions)?;
        ensure_secure_dir(&self.workspace)?;
        if create_logs {
            ensure_secure_dir(&self.logs)?;
        }
        Ok(())
    }
}

/// Non-destructive status returned by [`InstanceLock::probe_status`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstanceLockStatus {
    /// Lock file does not exist.
    Absent,
    /// Lock file exists and is not currently locked by any live process.
    Unlocked,
    /// Lock is actively held by a running `oms` process.
    Locked {
        /// Best-effort PID text stored in the lock file, if non-empty.
        holder_pid: Option<String>,
    },
}

/// OS-backed exclusive daemon instance lock (`std::fs::File::try_lock`) preventing two `oms serve`
/// processes from running concurrently against the same `<data-dir>`.
///
/// Released automatically when dropped or if the process terminates unexpectedly.
#[derive(Debug)]
pub struct InstanceLock {
    file: File,
    path: PathBuf,
}

impl InstanceLock {
    /// Non-destructively probes whether `lock_path` is currently locked without creating, opening
    /// for write, or truncating the lock file.
    pub fn probe_status(lock_path: &Path) -> Result<InstanceLockStatus> {
        let file = match File::open(lock_path) {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(InstanceLockStatus::Absent);
            }
            Err(err) => return Err(ServerError::Io(err)),
        };
        match file.try_lock_shared() {
            Ok(()) => Ok(InstanceLockStatus::Unlocked),
            Err(TryLockError::WouldBlock) => {
                let holder_pid = fs::read_to_string(lock_path)
                    .ok()
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty());
                Ok(InstanceLockStatus::Locked { holder_pid })
            }
            Err(TryLockError::Error(err)) => Err(ServerError::Io(err)),
        }
    }

    /// Acquires an exclusive non-blocking OS file lock on `lock_path` (creating it `0600` if
    /// needed) and writes the current PID for operator diagnostics.
    pub fn acquire(lock_path: &Path) -> Result<Self> {
        if let Some(parent) = lock_path.parent() {
            ensure_secure_dir(parent)?;
        }
        let mut opts = OpenOptions::new();
        opts.create(true).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        let mut file = opts.open(lock_path)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                let holder = fs::read_to_string(lock_path)
                    .ok()
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty());
                let detail = holder.map_or_else(String::new, |pid| format!(" (holder pid={pid})"));
                return Err(ServerError::Config(format!(
                    "another oms instance is already running against this data_dir (lock held on '{}'{detail})",
                    lock_path.display()
                )));
            }
            Err(TryLockError::Error(err)) => return Err(ServerError::Io(err)),
        }
        let _ = file.set_len(0);
        let _ = writeln!(file, "{}", std::process::id());
        let _ = file.flush();
        Ok(Self {
            file,
            path: lock_path.to_path_buf(),
        })
    }

    /// Path to the held instance lock file.
    #[inline]
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        // Explicitly issue `LOCK_UN` before closing the descriptor so the kernel lock on the open
        // file description releases immediately even if a concurrently forked child process has not
        // yet completed `exec()` (where `O_CLOEXEC` closes its inherited duplicate descriptor).
        let _ = self.file.unlock();
    }
}

fn resolve_under_root(root: &Path, candidate: &Path) -> PathBuf {
    if candidate.is_absolute() {
        normalize_lexical(candidate)
    } else {
        normalize_lexical(&root.join(candidate))
    }
}

fn validate_workspace_isolation(
    root_dir: &Path,
    protected_dirs: &[(&str, &Path)],
    workspace_dir: &Path,
) -> Result<()> {
    let norm_root = normalize_lexical(root_dir);
    let norm_workspace = normalize_lexical(workspace_dir);

    if norm_workspace == norm_root {
        return Err(ServerError::Validation(
            "workspace.dir must be an isolated subdirectory, never the server root data_dir"
                .to_owned(),
        ));
    }
    for (label, protected) in protected_dirs {
        let norm_protected = normalize_lexical(protected);
        if norm_workspace == norm_protected
            || norm_workspace.starts_with(&norm_protected)
            || norm_protected.starts_with(&norm_workspace)
        {
            return Err(ServerError::Validation(format!(
                "workspace.dir '{}' must never overlap {label} directory '{}'",
                workspace_dir.display(),
                protected.display()
            )));
        }
    }
    Ok(())
}
