// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for `host::migrate` versioned TOML forward migrations (`migrate` feature).

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use host::migrate::{
    INITIAL_TOML_SCHEMA_VERSION, TomlMigrationError, TomlMigrationOutcome, TomlSchemaSpec,
    load_and_migrate_versioned_toml, prepare_versioned_toml,
};
use host::{ensure_secure_dir, write_bytes_atomic};

use crate::TestResult;

static COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "o-machine-host-mig-{label}-{}-{n}",
            std::process::id()
        ));
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn versioned_toml_migrator_defaults_omitted_version_to_v1_and_upgrades_atomically() -> TestResult {
    let tmp = TempDir::new("toml-migrate");
    ensure_secure_dir(&tmp.0)?;
    let cfg_path = tmp.0.join("config.toml");
    let backup_dir = tmp.0.join("backups");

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
