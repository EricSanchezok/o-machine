// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use host::{
    HostError, ensure_secure_dir, normalize_lexical, verify_secret_file_not_world_readable,
    verify_secret_file_permissions, write_bytes_atomic, write_json_atomic,
    write_secret_0600_atomic, write_secret_0600_create_new,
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
fn secret_create_new_refuses_overwrite_and_symlinks_and_group_read_policy_is_enforced() -> TestResult
{
    let tmp = TempDir::new("secret-create-new");
    ensure_secure_dir(&tmp.0)?;

    let out = tmp.0.join("nested/recovery.key");
    write_secret_0600_create_new(&out, b"om_rec_first\n")?;
    assert_eq!(fs::read(&out)?, b"om_rec_first\n");

    // Refuses to overwrite an existing regular file.
    let Err(dup_err) = write_secret_0600_create_new(&out, b"om_rec_second\n") else {
        return Err("expected write_secret_0600_create_new to refuse existing file".into());
    };
    assert!(matches!(dup_err, HostError::Io { .. }));
    assert_eq!(fs::read(&out)?, b"om_rec_first\n");

    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt as _, symlink};

        assert_eq!(fs::metadata(&out)?.permissions().mode() & 0o777, 0o600);
        assert!(!verify_secret_file_not_world_readable(&out)?);

        // Group-readable secret mount (0440/0640) is accepted with advisory `true`.
        fs::set_permissions(&out, fs::Permissions::from_mode(0o440))?;
        assert!(verify_secret_file_not_world_readable(&out)?);

        // World-readable secret file (0644/0604) is strictly rejected.
        fs::set_permissions(&out, fs::Permissions::from_mode(0o604))?;
        let Err(world_err) = verify_secret_file_not_world_readable(&out) else {
            return Err("expected world-readable secret file to fail".into());
        };
        assert!(matches!(
            world_err,
            HostError::InsecurePermissions { mode: 0o604, .. }
        ));
        fs::set_permissions(&out, fs::Permissions::from_mode(0o600))?;

        // Symlink target must be rejected without writing to the link destination.
        let victim = tmp.0.join("victim.txt");
        let link = tmp.0.join("link.key");
        symlink(&victim, &link)?;
        let Err(sym_err) = write_secret_0600_create_new(&link, b"should_not_follow\n") else {
            return Err("expected symlink destination to fail".into());
        };
        assert!(matches!(sym_err, HostError::Io { .. }));
        assert!(!victim.exists(), "must never follow destination symlink");
    }

    Ok(())
}
