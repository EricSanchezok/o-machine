// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Integration tests for [`storage::FsSecretStore`] (`0600` per-namespace host secret vault).

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use kernel::store::SecretStore;
use storage::FsSecretStore;

use crate::TestResult;

static SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Result<Self, std::io::Error> {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "omachine-fs-secret-{label}-{}-{id}",
            std::process::id()
        ));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn fs_secret_store_round_trip_permissions_and_clear() -> TestResult {
    let tmp = TempDir::new("round-trip")?;
    let root = tmp.0.join("secrets");

    let store = FsSecretStore::open(&root)?;
    assert_eq!(store.get("mcp", "server:github").await?, None);
    assert!(store.list_keys("mcp").await?.is_empty());

    store
        .set("mcp", "server:github", "ghp_secret_123".to_owned())
        .await?;
    store
        .set("mcp", "oauth:linear", "{\"token\":\"abc\"}".to_owned())
        .await?;
    store.set("other", "k1", "v1".to_owned()).await?;

    let mcp_file = root.join("mcp.json");
    assert!(mcp_file.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let dir_mode = fs::metadata(&root)?.permissions().mode() & 0o777;
        let file_mode = fs::metadata(&mcp_file)?.permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);
    }

    // Reopen from disk to confirm durable atomic persistence.
    drop(store);
    let reopened = FsSecretStore::open(&root)?;
    assert_eq!(
        reopened.get("mcp", "server:github").await?.as_deref(),
        Some("ghp_secret_123")
    );
    assert_eq!(
        reopened.list_keys("mcp").await?,
        vec!["oauth:linear".to_owned(), "server:github".to_owned()]
    );

    // Deleting the last key of "other" removes other.json from disk.
    assert!(reopened.delete("other", "k1").await?);
    assert!(!reopened.delete("other", "k1").await?);
    assert!(!root.join("other.json").exists());

    // clear_namespace removes every key and deletes mcp.json.
    let cleared = reopened.clear_namespace("mcp").await?;
    assert_eq!(cleared, 2);
    assert!(!mcp_file.exists());
    assert_eq!(reopened.get("mcp", "server:github").await?, None);
    Ok(())
}

#[tokio::test]
async fn fs_secret_store_rejects_invalid_namespace_and_loose_permissions() -> TestResult {
    let tmp = TempDir::new("hardening")?;
    let root = tmp.0.join("secrets");
    let store = FsSecretStore::open(&root)?;

    for bad_ns in ["", "../escape", "BadCaps", "a/b"] {
        assert!(
            store.set(bad_ns, "k", "v".to_owned()).await.is_err(),
            "expected '{bad_ns}' rejected"
        );
    }

    store.set("mcp", "k", "secret".to_owned()).await?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let file = root.join("mcp.json");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644))?;
        assert!(store.get("mcp", "k").await.is_err());
        assert!(store.set("mcp", "k2", "v2".to_owned()).await.is_err());
    }
    Ok(())
}

#[tokio::test]
async fn fs_secret_store_clear_namespace_unlinks_corrupt_and_mispermissioned_files() -> TestResult {
    let tmp = TempDir::new("clear-corrupt")?;
    let root = tmp.0.join("secrets");
    let store = FsSecretStore::open(&root)?;

    // Corrupt JSON must never block extension uninstall.
    let corrupt_file = root.join("mcp.json");
    fs::write(&corrupt_file, "{not valid json")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&corrupt_file, fs::Permissions::from_mode(0o600))?;
    }
    assert_eq!(store.clear_namespace("mcp").await?, 0);
    assert!(!corrupt_file.exists());

    // Loose permissions (0644) must also be unlinked cleanly on uninstall.
    store.set("demo", "api_key", "secret".to_owned()).await?;
    let loose_file = root.join("demo.json");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&loose_file, fs::Permissions::from_mode(0o644))?;
        assert!(store.get("demo", "api_key").await.is_err());
    }
    let _ = store.clear_namespace("demo").await?;
    assert!(!loose_file.exists());
    // Subsequent re-install works cleanly on the vacated namespace.
    store.set("demo", "api_key", "fresh".to_owned()).await?;
    assert_eq!(
        store.get("demo", "api_key").await?.as_deref(),
        Some("fresh")
    );
    Ok(())
}
