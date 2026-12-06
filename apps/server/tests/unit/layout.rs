// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::fs;
use std::path::PathBuf;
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

    let data_dir = layout
        .sqlite_db_path()
        .parent()
        .ok_or("missing data dir")?
        .to_path_buf();
    assert!(layout.identity_dir().ends_with("identity"));
    assert!(data_dir.ends_with("data"));
    assert!(layout.secrets_dir().ends_with("secrets"));
    assert!(layout.extensions_dir().ends_with("extensions"));
    assert!(layout.logs_dir().ends_with("logs"));
    assert!(layout.workspace_dir().ends_with("workspace"));
    assert!(layout.identity_dir().is_dir());
    assert!(data_dir.is_dir());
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
            data_dir.as_path(),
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
