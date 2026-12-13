// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::BTreeMap;
use std::fs;

use om_ext_embodied::{EmbodiedLayout, EmbodiedMasterKey, EmbodiedVault};
use tempfile::tempdir;

use crate::TestResult;

#[test]
fn vault_encrypts_secrets_hashes_body_tokens_and_rejects_wrong_key() -> TestResult {
    let tmp = tempdir()?;
    let layout = EmbodiedLayout::ensure(tmp.path())?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(layout.root())?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }

    let vault = EmbodiedVault::open(&layout, None)?;
    vault.set_cerebellum_secret("deepseek_s1", "sk-super-secret-value-123".to_owned())?;
    assert!(vault.has_cerebellum_secret("deepseek_s1"));
    assert_eq!(
        vault
            .get_cerebellum_secret("deepseek_s1")
            .ok_or("missing secret")?
            .as_str(),
        "sk-super-secret-value-123"
    );

    let token = vault.create_body_token("body_alpha")?;
    assert!(token.starts_with("om-bt-"));
    assert!(vault.has_body_token("body_alpha"));
    assert_eq!(
        vault.authenticate_body_token(token.as_str()).as_deref(),
        Some("body_alpha")
    );
    assert_eq!(vault.authenticate_body_token("om-bt-wrong-token"), None);

    let on_disk = fs::read(layout.vault_path())?;
    assert!(!on_disk.windows(16).any(|w| w == b"sk-super-secret-"));
    assert!(!on_disk.windows(token.len()).any(|w| w == token.as_bytes()));

    let reopened = EmbodiedVault::open(&layout, None)?;
    assert_eq!(
        reopened
            .get_cerebellum_secret("deepseek_s1")
            .ok_or("missing persisted secret")?
            .as_str(),
        "sk-super-secret-value-123"
    );
    assert_eq!(
        reopened.authenticate_body_token(token.as_str()).as_deref(),
        Some("body_alpha")
    );

    let wrong_key = EmbodiedMasterKey::generate();
    assert!(EmbodiedVault::open_with_key(layout.vault_path(), wrong_key).is_err());

    assert!(reopened.revoke_body_token("body_alpha")?);
    assert_eq!(reopened.authenticate_body_token(token.as_str()), None);
    Ok(())
}

#[test]
fn vault_encrypts_patches_restores_and_deletes_stdio_secret_env() -> TestResult {
    let tmp = tempdir()?;
    let layout = EmbodiedLayout::ensure(tmp.path())?;
    let vault = EmbodiedVault::open(&layout, None)?;

    vault.set_body_secret_env(
        "mc_world",
        BTreeMap::from([
            ("API_TOKEN".to_owned(), "tok-secret-alpha-999".to_owned()),
            ("PROXY_PASS".to_owned(), "pass-secret-beta-888".to_owned()),
        ]),
    )?;
    assert_eq!(
        vault.body_secret_env_keys("mc_world"),
        vec!["API_TOKEN".to_owned(), "PROXY_PASS".to_owned()]
    );
    let dbg = format!("{vault:?}");
    assert!(!dbg.contains("tok-secret-alpha-999"));
    assert!(!dbg.contains("pass-secret-beta-888"));

    let on_disk = fs::read(layout.vault_path())?;
    assert!(!on_disk.windows(16).any(|w| w == b"tok-secret-alpha"));
    assert!(!on_disk.windows(16).any(|w| w == b"pass-secret-beta"));

    // Snapshot prior values and verify rollback restoration.
    let prior = vault.get_body_secret_env("mc_world");
    let changed = vault.patch_body_secret_env(
        "mc_world",
        Some(&BTreeMap::from([(
            "NEW_KEY".to_owned(),
            "new-secret-gamma".to_owned(),
        )])),
        &["PROXY_PASS".to_owned()],
        false,
    )?;
    assert!(changed);
    assert_eq!(
        vault.body_secret_env_keys("mc_world"),
        vec!["API_TOKEN".to_owned(), "NEW_KEY".to_owned()]
    );

    vault.restore_body_secret_env("mc_world", &prior)?;
    assert_eq!(
        vault.body_secret_env_keys("mc_world"),
        vec!["API_TOKEN".to_owned(), "PROXY_PASS".to_owned()]
    );
    assert_eq!(
        vault
            .get_body_secret_env("mc_world")
            .get("PROXY_PASS")
            .map(|v| v.as_str()),
        Some("pass-secret-beta-888")
    );

    // Re-apply patch and verify persistence across reopen.
    assert!(vault.patch_body_secret_env(
        "mc_world",
        Some(&BTreeMap::from([(
            "NEW_KEY".to_owned(),
            "new-secret-gamma".to_owned(),
        )])),
        &["PROXY_PASS".to_owned()],
        false,
    )?);

    // No-op patch returns changed == false.
    assert!(!vault.patch_body_secret_env("mc_world", None, &["NON_EXISTENT".to_owned()], false)?);

    let reopened = EmbodiedVault::open(&layout, None)?;
    let loaded = reopened.get_body_secret_env("mc_world");
    assert_eq!(
        loaded.get("API_TOKEN").map(|v| v.as_str()),
        Some("tok-secret-alpha-999")
    );
    assert_eq!(
        loaded.get("NEW_KEY").map(|v| v.as_str()),
        Some("new-secret-gamma")
    );
    assert!(!loaded.contains_key("PROXY_PASS"));

    // Reject invalid env key names and NUL values fail-closed.
    assert!(
        reopened
            .set_body_secret_env(
                "mc_world",
                BTreeMap::from([("BAD-KEY".to_owned(), "1".to_owned())])
            )
            .is_err()
    );
    assert!(
        reopened
            .set_body_secret_env(
                "mc_world",
                BTreeMap::from([("GOOD_KEY".to_owned(), "has\0nul".to_owned())]),
            )
            .is_err()
    );

    assert!(reopened.delete_body_secret_env("mc_world")?);
    assert!(reopened.body_secret_env_keys("mc_world").is_empty());
    assert!(!reopened.delete_body_secret_env("mc_world")?);
    Ok(())
}
