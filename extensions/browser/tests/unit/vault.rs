// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::error::Error;

use om_ext_browser::contract::{CredentialSetRequest, SecretField};
use om_ext_browser::layout::BrowserLayout;
use om_ext_browser::vault::{
    BrowserCredentialVault, BrowserMasterKey, generate_totp_sha1_base32, generate_totp_sha1_raw,
};
use tempfile::tempdir;

type TestResult = Result<(), Box<dyn Error>>;

#[test]
fn master_key_hkdf_domain_separation_and_roundtrip() -> TestResult {
    let tmp = tempdir()?;
    let key_path = tmp.path().join("master.key");

    let key1 = BrowserMasterKey::load_or_init(&key_path, true)?;
    let key2 = BrowserMasterKey::load_or_init(&key_path, false)?;

    let state1 = key1.derive_pinchtab_state_key()?;
    let state2 = key2.derive_pinchtab_state_key()?;
    assert_eq!(&*state1, &*state2);
    assert_eq!(state1.len(), 64);

    let vault_sub = key1.derive_subkey(b"omachine:browser:vault:v1")?;
    let state_sub = key1.derive_subkey(b"omachine:browser:state:v1")?;
    assert_ne!(&*vault_sub, &*state_sub);

    let dbg = format!("{key1:?}");
    assert!(dbg.contains("REDACTED"));
    assert!(!dbg.contains(&*state1));

    let sealed = key1.encrypt_state("work", b"{\"cookies\":[]}")?;
    assert!(!String::from_utf8_lossy(&sealed).contains("cookies"));
    let dec = key1.decrypt_state("work", &sealed)?;
    assert_eq!(&*dec, b"{\"cookies\":[]}");
    assert!(key1.decrypt_state("other", &sealed).is_err());

    let wrong_key = BrowserMasterKey::generate();
    assert!(wrong_key.decrypt_state("work", &sealed).is_err());
    Ok(())
}

#[test]
fn credential_vault_encrypts_at_rest_redacts_debug_and_rejects_wrong_key() -> TestResult {
    let tmp = tempdir()?;
    let layout = BrowserLayout::ensure(tmp.path())?;
    let key = BrowserMasterKey::generate();
    let vault =
        BrowserCredentialVault::open_with_key(layout.credentials_vault_path(), key.clone())?;

    let req = CredentialSetRequest {
        id: "github_work".to_owned(),
        domains: vec!["github.com".to_owned(), "*.github.com".to_owned()],
        username: "octocat".to_owned(),
        password: "super-secret-password-999".to_owned(),
        totp_secret: Some("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ".to_owned()),
    };
    let req_dbg = format!("{req:?}");
    assert!(!req_dbg.contains("super-secret-password-999"));
    assert!(!req_dbg.contains("GEZDGNBVGY3TQOJQ"));

    let summary = vault.upsert(req)?;
    assert_eq!(summary.id, "github_work");
    assert!(summary.has_totp);

    let on_disk = std::fs::read(layout.credentials_vault_path())?;
    assert!(!String::from_utf8_lossy(&on_disk).contains("super-secret-password-999"));
    assert!(!String::from_utf8_lossy(&on_disk).contains("octocat"));

    let reopened = BrowserCredentialVault::open_with_key(layout.credentials_vault_path(), key)?;
    let resolved_pw = reopened.resolve_fill("github_work", SecretField::Password, 59)?;
    assert_eq!(&*resolved_pw.value, "super-secret-password-999");

    let resolved_totp = reopened.resolve_fill("github_work", SecretField::Totp, 59)?;
    assert_eq!(&*resolved_totp.value, "287082");

    let wrong = BrowserMasterKey::generate();
    assert!(BrowserCredentialVault::open_with_key(layout.credentials_vault_path(), wrong).is_err());

    assert!(reopened.delete("github_work")?);
    assert_eq!(reopened.count(), 0);
    Ok(())
}

#[test]
fn rfc_6238_sha1_totp_test_vectors() -> TestResult {
    let seed = b"12345678901234567890";
    assert_eq!(generate_totp_sha1_raw(seed, 59, 30, 6)?, "287082");
    assert_eq!(
        generate_totp_sha1_raw(seed, 1_111_111_109, 30, 6)?,
        "081804"
    );
    assert_eq!(
        generate_totp_sha1_raw(seed, 1_234_567_890, 30, 6)?,
        "005924"
    );
    assert_eq!(
        generate_totp_sha1_raw(seed, 2_000_000_000, 30, 6)?,
        "279037"
    );

    let b32 = "gezd gn bv gy3t qojq gezd gnbv gy3t qojq";
    assert_eq!(generate_totp_sha1_base32(b32, 59, 30, 6)?, "287082");
    Ok(())
}
