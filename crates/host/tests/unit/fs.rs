// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use host::migrate::{
    INITIAL_TOML_SCHEMA_VERSION, TomlMigrationError, TomlMigrationOutcome, TomlSchemaSpec,
    load_and_migrate_versioned_toml, prepare_versioned_toml,
};
use host::{
    HostError, ensure_secure_dir, normalize_lexical, verify_secret_file_permissions,
    write_bytes_atomic, write_json_atomic, write_secret_0600_atomic,
};
use serde_json::json;

use crate::TestResult;

static COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "o-machine-host-unit-{label}-{}-{n}",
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
fn atomic_writes_and_0600_permission_verification_work_end_to_end() -> TestResult {
    let tmp = TempDir::new("fs");
    ensure_secure_dir(&tmp.0)?;

    let plain = tmp.0.join("nested/hello.txt");
    write_bytes_atomic(&plain, b"hello world")?;
    assert_eq!(fs::read(&plain)?, b"hello world");

    let json_path = tmp.0.join("meta.json");
    write_json_atomic(&json_path, &json!({ "ok": true }))?;
    assert!(fs::read_to_string(&json_path)?.contains("\"ok\": true"));

    let secret = tmp.0.join("tokens/default.token");
    write_secret_0600_atomic(&secret, b"om_tok_secret\n")?;
    verify_secret_file_permissions(&secret)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(fs::metadata(&tmp.0)?.permissions().mode() & 0o777, 0o700);
        let secret_parent = secret.parent().ok_or("missing secret parent dir")?;
        assert_eq!(
            fs::metadata(secret_parent)?.permissions().mode() & 0o777,
            0o700,
            "write_secret_0600_atomic must create parent directories with 0700"
        );
        assert_eq!(fs::metadata(&secret)?.permissions().mode() & 0o777, 0o600);

        fs::set_permissions(&secret, fs::Permissions::from_mode(0o644))?;
        let Err(err) = verify_secret_file_permissions(&secret) else {
            return Err("expected 0644 secret file to fail permission check".into());
        };
        assert!(matches!(
            err,
            HostError::InsecurePermissions { mode: 0o644, .. }
        ));
        assert!(err.to_string().contains("chmod 600"));
    }

    Ok(())
}

#[test]
fn normalize_lexical_collapses_dot_and_parent_segments() {
    assert_eq!(
        normalize_lexical(Path::new("/var/lib/./o-machine/../o-machine-server/data")),
        PathBuf::from("/var/lib/o-machine-server/data")
    );
    assert_eq!(
        normalize_lexical(Path::new("a/./b/../c")),
        PathBuf::from("a/c")
    );
}

#[test]
fn versioned_toml_migrator_defaults_omitted_version_to_v1_and_upgrades_atomically() -> TestResult {
    let tmp = TempDir::new("toml-migrate");
    ensure_secure_dir(&tmp.0)?;
    let cfg_path = tmp.0.join("config.toml");
    let backup_dir = tmp.0.join("backups");

    // Legacy file omitting `schema_version` MUST be treated as v1 so v1 -> v2 migration runs.
    let legacy_raw = "title = \"legacy\"\n";
    write_bytes_atomic(&cfg_path, legacy_raw.as_bytes())?;

    let v2_spec = TomlSchemaSpec {
        file_label: "config.toml",
        binary_name: "oms",
        target_version: 2,
    };
    let prepared = prepare_versioned_toml(legacy_raw, v2_spec, |from, table| {
        assert_eq!(from, INITIAL_TOML_SCHEMA_VERSION);
        table.insert("migrated".to_owned(), toml::Value::Boolean(true));
        Ok(())
    })?;
    assert_eq!(prepared.from_version, 1);
    assert_eq!(prepared.to_version, 2);
    assert!(
        prepared
            .upgraded_toml
            .as_deref()
            .is_some_and(|s| s.contains("schema_version = 2") && s.contains("migrated = true"))
    );

    let (effective, outcome) =
        load_and_migrate_versioned_toml(&cfg_path, Some(&backup_dir), v2_spec, |from, table| {
            assert_eq!(from, 1);
            table.insert("migrated".to_owned(), toml::Value::Boolean(true));
            Ok(())
        })?;
    assert!(effective.contains("schema_version = 2"));
    assert!(effective.contains("migrated = true"));
    let TomlMigrationOutcome::Upgraded {
        from,
        to,
        backup_path,
    } = outcome
    else {
        return Err("expected Upgraded outcome for omitted-version v1 file under target v2".into());
    };
    assert_eq!((from, to), (1, 2));
    assert_eq!(fs::read_to_string(&backup_path)?, legacy_raw);
    assert_eq!(fs::read_to_string(&cfg_path)?, effective);

    // Newer schema_version must fail fast with NewerVersionUnsupported.
    let v1_spec = TomlSchemaSpec {
        file_label: "config.toml",
        binary_name: "oms",
        target_version: 1,
    };
    let err = prepare_versioned_toml("schema_version = 3\n", v1_spec, |_, _| Ok(()))
        .err()
        .ok_or("expected newer schema_version rejection")?;
    assert!(matches!(
        err,
        TomlMigrationError::NewerVersionUnsupported {
            found: 3,
            supported: 1,
            ..
        }
    ));
    Ok(())
}
