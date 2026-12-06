// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Integration tests for hardened [`storage::FsSecretStore`] (`XChaCha20-Poly1305` +
//! `HKDF-SHA256` per-namespace AEAD vaults, `SecretMasterKey`, `O_NOFOLLOW`/`fstat` guards,
//! atomic `compare_and_set`, and `SecretStoreQuota`).

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use kernel::store::SecretStore;
use storage::{FsSecretStore, MASTER_KEY_PREFIX, SecretMasterKey, SecretStoreQuota};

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
async fn fs_secret_store_round_trip_encryption_permissions_and_clear() -> TestResult {
    let tmp = TempDir::new("round-trip")?;
    let root = tmp.0.join("secrets");
    let key_path = tmp.0.join("identity").join("vault.key");

    let master_key = SecretMasterKey::load_or_init_file(&key_path)?;
    assert!(master_key.to_encoded().starts_with(MASTER_KEY_PREFIX));
    let key_dbg = format!("{master_key:?}");
    assert!(key_dbg.contains("[REDACTED]"));

    let store = FsSecretStore::open(&root, master_key)?;
    assert_eq!(store.get("mcp", "server:github").await?, None);
    let initial_keys = store.list_keys("mcp").await?;
    assert!(
        initial_keys.is_empty(),
        "expected no initial secret keys: {initial_keys:?}"
    );

    store
        .set("mcp", "server:github", "ghp_secret_123".to_owned())
        .await?;
    store
        .set("mcp", "oauth:linear", "{\"token\":\"abc\"}".to_owned())
        .await?;
    store.set("other", "k1", "v1".to_owned()).await?;

    let mcp_vault = root.join("mcp.vault");
    assert!(mcp_vault.is_file());

    // Raw encrypted vault on disk must contain zero plaintext key or secret substrings.
    let raw_bytes = fs::read(&mcp_vault)?;
    assert!(raw_bytes.starts_with(b"OMSV\x01"));
    let lossy = String::from_utf8_lossy(&raw_bytes);
    assert!(!lossy.contains("ghp_secret_123"));
    assert!(!lossy.contains("server:github"));
    assert!(!lossy.contains("oauth:linear"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(fs::metadata(&root)?.permissions().mode() & 0o777, 0o700);
        assert_eq!(
            fs::metadata(&mcp_vault)?.permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::metadata(&key_path)?.permissions().mode() & 0o777, 0o600);
    }

    // Reopen from disk using the persisted `vault.key` to verify durable decryption.
    drop(store);
    let reloaded_key = SecretMasterKey::load_or_init_file(&key_path)?;
    let reopened = FsSecretStore::open(&root, reloaded_key)?;
    assert_eq!(
        reopened.get("mcp", "server:github").await?.as_deref(),
        Some("ghp_secret_123")
    );
    assert_eq!(
        reopened.list_keys("mcp").await?,
        vec!["oauth:linear".to_owned(), "server:github".to_owned()]
    );

    // Deleting the last key of "other" removes other.vault from disk.
    assert!(reopened.delete("other", "k1").await?);
    assert!(!reopened.delete("other", "k1").await?);
    assert!(!root.join("other.vault").exists());

    // clear_namespace removes every key and deletes mcp.vault.
    assert_eq!(reopened.clear_namespace("mcp").await?, 2);
    assert!(!mcp_vault.exists());
    assert_eq!(reopened.get("mcp", "server:github").await?, None);
    Ok(())
}

#[tokio::test]
async fn fs_secret_store_detects_tampering_wrong_key_cross_namespace_swap_and_symlinks()
-> TestResult {
    let tmp = TempDir::new("tamper")?;
    let root = tmp.0.join("secrets");
    let master = SecretMasterKey::generate();
    let store = FsSecretStore::open(&root, master.clone())?;

    store.set("mcp", "tok", "secret-a".to_owned()).await?;
    store.set("feishu", "tok", "secret-b".to_owned()).await?;

    // 1. Wrong master key fails authentication.
    let wrong_store = FsSecretStore::open(&root, SecretMasterKey::generate())?;
    assert!(wrong_store.get("mcp", "tok").await.is_err());

    // 2. Cross-namespace vault swap fails HKDF + AAD authentication.
    let mcp_bytes = fs::read(root.join("mcp.vault"))?;
    fs::write(root.join("feishu.vault"), &mcp_bytes)?;
    assert!(store.get("feishu", "tok").await.is_err());

    // 3. Bit-flip tampering in ciphertext fails Poly1305 authentication.
    let mut flipped = mcp_bytes;
    if let Some(last) = flipped.last_mut() {
        *last ^= 0x01;
    }
    fs::write(root.join("mcp.vault"), &flipped)?;
    assert!(store.get("mcp", "tok").await.is_err());

    // 4. Symlink replacement rejected atomically via O_NOFOLLOW (Unix).
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt as _, symlink};
        let decoy = tmp.0.join("decoy.vault");
        fs::write(&decoy, b"OMSV\x01decoy")?;
        fs::set_permissions(&decoy, fs::Permissions::from_mode(0o600))?;
        let sym_path = root.join("sym.vault");
        symlink(&decoy, &sym_path)?;
        assert!(store.get("sym", "k").await.is_err());
        assert!(store.set("sym", "k", "v".to_owned()).await.is_err());
    }
    Ok(())
}

#[tokio::test]
async fn fs_secret_store_compare_and_set_is_atomic_and_enforces_quotas() -> TestResult {
    let tmp = TempDir::new("cas-quota")?;
    let root = tmp.0.join("secrets");
    let quota = SecretStoreQuota {
        max_keys_per_namespace: 2,
        max_value_bytes: 16,
        max_namespace_bytes: 30,
    };
    let store = Arc::new(FsSecretStore::open_with_quota(
        &root,
        SecretMasterKey::generate(),
        quota,
    )?);

    // 8 concurrent create-if-absent contenders: exactly 1 MUST win.
    let mut tasks = Vec::new();
    for i in 0..8_u32 {
        let s = Arc::clone(&store);
        tasks.push(tokio::spawn(async move {
            s.compare_and_set("mcp", "oauth", None, Some(format!("tok-{i}")))
                .await
        }));
    }
    let mut winners = 0_u32;
    for t in tasks {
        if t.await?? {
            winners += 1;
        }
    }
    assert_eq!(winners, 1);

    let current = store
        .get("mcp", "oauth")
        .await?
        .ok_or("winner secret missing")?;
    assert!(
        !store
            .compare_and_set("mcp", "oauth", Some("wrong"), Some("tok-next".to_owned()))
            .await?
    );
    assert!(
        store
            .compare_and_set("mcp", "oauth", Some(&current), Some("tok-next".to_owned()))
            .await?
    );
    assert_eq!(
        store.get("mcp", "oauth").await?.as_deref(),
        Some("tok-next")
    );

    // Quota enforcement: oversized value, max_keys_per_namespace, and max_namespace_bytes.
    assert!(
        store
            .set("mcp", "big", "0123456789abcdefX".to_owned())
            .await
            .is_err()
    );
    store.set("mcp", "k2", "val2".to_owned()).await?;
    assert!(store.set("mcp", "k3", "v3".to_owned()).await.is_err());
    assert!(
        store
            .set("mcp", "k2", "0123456789abcdef".to_owned())
            .await
            .is_err()
    );

    // Conditional delete of remaining keys removes the `.vault` file cleanly.
    assert!(
        store
            .compare_and_set("mcp", "k2", Some("val2"), None)
            .await?
    );
    assert!(
        store
            .compare_and_set("mcp", "oauth", Some("tok-next"), None)
            .await?
    );
    assert!(!root.join("mcp.vault").exists());
    Ok(())
}

#[tokio::test]
async fn fs_secret_store_rejects_invalid_namespace_and_unlinks_corrupt_on_clear() -> TestResult {
    let tmp = TempDir::new("hardening")?;
    let root = tmp.0.join("secrets");
    let store = FsSecretStore::open(&root, SecretMasterKey::generate())?;

    for bad_ns in ["", "../escape", "BadCaps", "a/b"] {
        assert!(
            store.set(bad_ns, "k", "v".to_owned()).await.is_err(),
            "expected '{bad_ns}' rejected"
        );
    }

    // Corrupt ciphertext must never block extension uninstall.
    let corrupt_file = root.join("mcp.vault");
    fs::write(&corrupt_file, b"not-a-valid-vault")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&corrupt_file, fs::Permissions::from_mode(0o600))?;
    }
    assert_eq!(store.clear_namespace("mcp").await?, 0);
    assert!(!corrupt_file.exists());

    // Loose permissions (0644) fail reads/writes and still unlink cleanly on clear_namespace.
    store.set("demo", "api_key", "secret".to_owned()).await?;
    let loose_file = root.join("demo.vault");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&loose_file, fs::Permissions::from_mode(0o644))?;
        assert!(store.get("demo", "api_key").await.is_err());
        assert!(store.set("demo", "k2", "v2".to_owned()).await.is_err());
    }
    // Reserved host internal vault namespaces (such as `"oracle"`) persist encrypted outside SQLite.
    store
        .set("oracle", "provider:openai", "sk_host_secret".to_owned())
        .await?;
    assert_eq!(
        store.get("oracle", "provider:openai").await?.as_deref(),
        Some("sk_host_secret")
    );
    assert!(store.get("../escape", "k").await.is_err());

    let _ = store.clear_namespace("demo").await?;
    assert!(!loose_file.exists());
    store.set("demo", "api_key", "fresh".to_owned()).await?;
    assert_eq!(
        store.get("demo", "api_key").await?.as_deref(),
        Some("fresh")
    );
    Ok(())
}
