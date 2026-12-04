// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use o_machine_server::{DaemonConfig, ServerError, ServerLayout};

use crate::TestResult;

static COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "o-machine-layout-unit-{label}-{}-{n}",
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
fn server_layout_partitions_directories_and_enforces_0700_permissions() -> TestResult {
    let tmp = TempDir::new("dirs");
    let cfg = DaemonConfig::default();
    let layout = ServerLayout::from_config(&tmp.0, &cfg)?;
    layout.ensure_directories(true)?;

    assert!(layout.identity_dir().ends_with("identity"));
    assert!(layout.storage_dir().ends_with("data"));
    assert!(layout.secrets_dir().ends_with("secrets"));
    assert!(layout.extensions_dir().ends_with("extensions"));
    assert!(layout.logs_dir().ends_with("logs"));
    assert!(layout.workspace_dir().ends_with("workspace"));
    assert!(layout.identity_dir().is_dir());
    assert!(layout.storage_dir().is_dir());
    assert!(layout.secrets_dir().is_dir());
    assert!(layout.extensions_dir().is_dir());
    assert!(layout.logs_dir().is_dir());
    assert!(layout.workspace_dir().is_dir());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        for dir in [
            layout.root_dir(),
            layout.identity_dir(),
            layout.storage_dir(),
            layout.secrets_dir(),
            layout.extensions_dir(),
            layout.logs_dir(),
            layout.workspace_dir(),
        ] {
            let mode = fs::metadata(dir)?.permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "directory '{}' must be 0700", dir.display());
        }
    }
    Ok(())
}

#[test]
fn workspace_isolation_rejects_root_identity_data_or_logs_overlap() {
    let tmp = TempDir::new("overlap");

    for bad_ws in [
        ".",
        "identity",
        "identity/nested",
        "data",
        "data/sub",
        "secrets",
        "secrets/mcp",
        "extensions",
        "extensions/mcp",
        "logs",
    ] {
        let mut cfg = DaemonConfig::default();
        cfg.workspace.dir = PathBuf::from(bad_ws);
        assert!(
            matches!(
                ServerLayout::from_config(&tmp.0, &cfg),
                Err(ServerError::Validation(_))
            ),
            "workspace '{bad_ws}' must be rejected"
        );
    }

    // Setting workspace to the exact absolute root or identity path must also fail.
    let mut abs_root = DaemonConfig::default();
    abs_root.workspace.dir = tmp.0.clone();
    assert!(matches!(
        ServerLayout::from_config(&tmp.0, &abs_root),
        Err(ServerError::Validation(_))
    ));
}

#[test]
fn resolve_workspace_path_confines_normal_paths_and_blocks_escapes() -> TestResult {
    let tmp = TempDir::new("confine");
    let layout = ServerLayout::from_config(&tmp.0, &DaemonConfig::default())?;
    layout.ensure_directories(false)?;

    let ok_path = layout.resolve_workspace_path(Path::new("notes/today.md"))?;
    assert!(ok_path.starts_with(layout.workspace_dir().canonicalize()?));

    // Reject parent traversal and absolute paths.
    assert!(matches!(
        layout.resolve_workspace_path(Path::new("../identity/signing.key")),
        Err(ServerError::Validation(_))
    ));
    assert!(matches!(
        layout.resolve_workspace_path(Path::new("/etc/passwd")),
        Err(ServerError::Validation(_))
    ));

    // Reject symlink escaping outside workspace_dir on Unix (both live and dangling symlinks).
    #[cfg(unix)]
    {
        let link = layout.workspace_dir().join("escape");
        std::os::unix::fs::symlink(layout.identity_dir(), &link)?;
        assert!(matches!(
            layout.resolve_workspace_path(Path::new("escape/signing.key")),
            Err(ServerError::Validation(_))
        ));

        let dangling_rel = layout.workspace_dir().join("dangling_rel");
        std::os::unix::fs::symlink("../identity/new_key.pem", &dangling_rel)?;
        assert!(matches!(
            layout.resolve_workspace_path(Path::new("dangling_rel")),
            Err(ServerError::Validation(_))
        ));

        let dangling_abs = layout.workspace_dir().join("dangling_abs");
        std::os::unix::fs::symlink("/etc/omachine_nonexistent_target", &dangling_abs)?;
        assert!(matches!(
            layout.resolve_workspace_path(Path::new("dangling_abs")),
            Err(ServerError::Validation(_))
        ));

        // Chained dangling symlink through an escaping intermediate symlink must also be rejected.
        let chain_link = layout.workspace_dir().join("chain_to_escape");
        std::os::unix::fs::symlink("escape/nonexistent_child", &chain_link)?;
        assert!(matches!(
            layout.resolve_workspace_path(Path::new("chain_to_escape")),
            Err(ServerError::Validation(_))
        ));
    }
    Ok(())
}
