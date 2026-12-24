// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use o_machine_homie_core::runtime::{
    is_macos_package_bundle, is_safe_native_open_extension, prune_blob_cache_dir,
};
use o_machine_homie_core::{
    ENV_SPECS, HomieLayout, OMACHINE_HOMIE_DIR, OMACHINE_HOMIE_LOG_LEVEL,
    OMACHINE_HOMIE_WORKSPACE_BIN, resolve_env_from, sanitize_download_filename,
};
use tempfile::TempDir;

#[test]
fn env_specs_enforce_canonical_omachine_homie_prefix() {
    assert!(!ENV_SPECS.is_empty());
    for spec in ENV_SPECS {
        assert!(
            spec.name.starts_with("OMACHINE_HOMIE_"),
            "env var '{}' must start with 'OMACHINE_HOMIE_'",
            spec.name
        );
    }
}

#[test]
fn resolve_env_prefers_explicit_homie_dir_over_home() {
    let resolved = resolve_env_from(|key| match key {
        "HOME" => Some("/Users/demo".to_owned()),
        OMACHINE_HOMIE_DIR => Some("/custom/homie-data".to_owned()),
        OMACHINE_HOMIE_WORKSPACE_BIN => Some("/opt/oms-ext-workspace".to_owned()),
        OMACHINE_HOMIE_LOG_LEVEL => Some("debug".to_owned()),
        _ => None,
    });
    assert_eq!(resolved.homie_dir, PathBuf::from("/custom/homie-data"));
    assert_eq!(
        resolved.download_dir,
        PathBuf::from("/Users/demo/Downloads")
    );
    assert_eq!(
        resolved.workspace_bin,
        Some(PathBuf::from("/opt/oms-ext-workspace"))
    );
    assert_eq!(resolved.log_level.as_deref(), Some("debug"));
}

#[test]
fn resolve_env_falls_back_through_home_userprofile_and_trims_whitespace() {
    let from_home = resolve_env_from(|key| match key {
        OMACHINE_HOMIE_DIR => Some("   ".to_owned()),
        "HOME" => Some("  /Users/alice  ".to_owned()),
        OMACHINE_HOMIE_WORKSPACE_BIN | OMACHINE_HOMIE_LOG_LEVEL => Some("\t \n".to_owned()),
        _ => None,
    });
    assert_eq!(
        from_home.homie_dir,
        PathBuf::from("/Users/alice/.o-machine-homie")
    );
    assert_eq!(
        from_home.download_dir,
        PathBuf::from("/Users/alice/Downloads")
    );
    assert!(from_home.workspace_bin.is_none());
    assert!(from_home.log_level.is_none());

    let from_userprofile = resolve_env_from(|key| match key {
        "USERPROFILE" => Some("C:\\Users\\alice".to_owned()),
        _ => None,
    });
    assert_eq!(
        from_userprofile.homie_dir,
        PathBuf::from("C:\\Users\\alice").join(".o-machine-homie")
    );
    assert_eq!(
        from_userprofile.download_dir,
        PathBuf::from("C:\\Users\\alice").join("Downloads")
    );

    let fallback = resolve_env_from(|_| None);
    assert_eq!(fallback.homie_dir, PathBuf::from(".o-machine-homie"));
    assert_eq!(
        fallback.download_dir,
        PathBuf::from(".o-machine-homie").join("downloads")
    );
}

#[test]
fn homie_layout_partitions_settings_machines_tokens_cache_downloads_and_workspace() {
    let layout = HomieLayout::with_default_downloads(
        "/Users/demo/.o-machine-homie",
        "/Users/demo/Downloads",
    );
    assert_eq!(
        layout.settings_path(),
        PathBuf::from("/Users/demo/.o-machine-homie/settings.toml")
    );
    assert_eq!(
        layout.machines_path(),
        PathBuf::from("/Users/demo/.o-machine-homie/machines.toml")
    );
    assert_eq!(
        layout.tokens_dir(),
        PathBuf::from("/Users/demo/.o-machine-homie/tokens")
    );
    assert_eq!(
        layout.default_workspace_dir(),
        PathBuf::from("/Users/demo/.o-machine-homie/workspace")
    );
    assert_eq!(
        layout.blob_cache_dir(),
        PathBuf::from("/Users/demo/.o-machine-homie/cache/blobs")
    );
    assert_eq!(
        layout.logs_dir(),
        PathBuf::from("/Users/demo/.o-machine-homie/logs")
    );
    assert_eq!(
        layout.default_download_dir(),
        PathBuf::from("/Users/demo/Downloads")
    );
}

#[test]
fn prune_blob_cache_dir_evicts_oldest_buckets_by_count_and_bytes() -> crate::TestResult {
    let dir = TempDir::new()?;
    let b1 = dir.path().join("bucket_old");
    let b2 = dir.path().join("bucket_mid");
    let b3 = dir.path().join("bucket_new");
    let base = SystemTime::now();
    // `prune_blob_cache_dir` takes `max(bucket_dir_mtime, file_mtimes)`, so set each file's
    // mtime deterministically ahead of `base` in strictly ascending order (`b1 < b2 < b3`).
    for (bucket, file, byte, offset_secs) in [
        (&b1, "a.bin", 1u8, 100),
        (&b2, "b.bin", 2u8, 200),
        (&b3, "c.bin", 3u8, 300),
    ] {
        std::fs::create_dir_all(bucket)?;
        let path = bucket.join(file);
        std::fs::write(&path, vec![byte; 64])?;
        std::fs::File::options()
            .write(true)
            .open(&path)?
            .set_modified(base + Duration::from_secs(offset_secs))?;
    }

    // Evict down to max 2 buckets (oldest `bucket_old` removed first).
    prune_blob_cache_dir(dir.path(), 1024, 2);
    assert!(!b1.exists(), "oldest bucket should be evicted");
    assert!(b2.exists());
    assert!(b3.exists());

    // Evict down to max 80 bytes (leaves only newest `bucket_new` at 64 bytes).
    prune_blob_cache_dir(dir.path(), 80, 10);
    assert!(
        !b2.exists(),
        "second-oldest bucket should be evicted by byte cap"
    );
    assert!(b3.exists(), "newest bucket should remain under byte cap");
    Ok(())
}

#[test]
fn sanitize_download_filename_strips_traversal_and_infers_mime_extensions() {
    for extension in ["heic", "heif", "avif"] {
        assert_eq!(
            sanitize_download_filename(None, Some(&format!("image/{extension}"))),
            format!("attachment.{extension}")
        );
    }
    assert_eq!(
        sanitize_download_filename(
            Some("../../welding-robot-brief.md"),
            Some("text/markdown; charset=utf-8")
        ),
        "welding-robot-brief.md"
    );
    assert_eq!(
        sanitize_download_filename(Some("C:\\temp\\中文:简报?.csv"), Some("text/csv")),
        "中文_简报_.csv"
    );
    assert_eq!(
        sanitize_download_filename(Some("notes"), Some("text/markdown; charset=utf-8")),
        "notes.md"
    );
    assert_eq!(
        sanitize_download_filename(None, Some("application/pdf")),
        "attachment.pdf"
    );
    assert_eq!(
        sanitize_download_filename(Some("..."), Some("application/octet-stream")),
        "attachment"
    );
    let very_long = format!("{}.md", "a".repeat(250));
    let clamped = sanitize_download_filename(Some(&very_long), Some("text/markdown"));
    assert!(
        std::path::Path::new(&clamped)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
    );
    assert!(clamped.len() <= 180);

    // 100 CJK chars = 300 UTF-8 bytes; must clamp by UTF-8 bytes (<= 180) so APFS/ext4 atomic
    // temp suffixes (+38 bytes) never hit ENAMETOOLONG.
    let long_cjk = format!("{}.md", "测".repeat(100));
    let clamped_cjk = sanitize_download_filename(Some(&long_cjk), Some("text/markdown"));
    assert!(
        clamped_cjk.len() <= 180,
        "expected <= 180 UTF-8 bytes, got {} bytes",
        clamped_cjk.len()
    );
    assert!(
        std::path::Path::new(&clamped_cjk)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
    );

    // BiDi override spoofing (`\u{202e}`) is stripped and Windows reserved device names are escaped.
    assert_eq!(
        sanitize_download_filename(Some("report\u{202e}fdp.exe"), None),
        "reportfdp.exe"
    );
    assert_eq!(
        sanitize_download_filename(Some("CON.txt"), Some("text/plain")),
        "_CON.txt"
    );
    assert_eq!(sanitize_download_filename(Some("nul"), None), "_nul");
}

#[test]
fn native_open_extension_allowlist_and_macos_bundle_guards_block_executables() {
    for safe in [
        "brief.md",
        "photo.PNG",
        "report.pdf",
        "archive.zip",
        "clip.mp4",
        "data.csv",
    ] {
        assert!(
            is_safe_native_open_extension(std::path::Path::new(safe)),
            "expected safe preview extension for {safe}"
        );
        assert!(!is_macos_package_bundle(std::path::Path::new(safe)));
    }
    for dangerous in [
        "run.command",
        "exploit.sh",
        "payload.bat",
        "tool.exe",
        "script.ps1",
        "macro.vbs",
        "page.html",
        "vector.svg",
        "Evil.app",
        "Auto.workflow",
        "Install.pkg",
        "noext",
    ] {
        assert!(
            !is_safe_native_open_extension(std::path::Path::new(dangerous)),
            "expected unsafe native-open extension to be blocked: {dangerous}"
        );
    }
    assert!(is_macos_package_bundle(std::path::Path::new(
        "/tmp/Evil.app"
    )));
    assert!(is_macos_package_bundle(std::path::Path::new(
        "/tmp/Auto.workflow"
    )));
    assert!(is_macos_package_bundle(std::path::Path::new(
        "/tmp/Install.pkg"
    )));
}

#[test]
fn pruning_spares_incoming_files_and_legacy_transfers_under_pressure() -> crate::TestResult {
    let dir = TempDir::new()?;
    let legacy = dir.path().join("legacy");
    let evictable = dir.path().join("complete");
    std::fs::create_dir_all(&legacy)?;
    std::fs::create_dir_all(&evictable)?;
    let current = dir.path().join(".homie-abcd.part");
    let previous = legacy.join(".homie-efgh.part");
    for path in [&current, &previous, &evictable.join("book.txt")] {
        std::fs::write(path, b"copy")?;
    }
    prune_blob_cache_dir(dir.path(), 0, 0);
    assert!(!evictable.exists());
    assert_eq!(std::fs::read(current)?, b"copy");
    assert_eq!(std::fs::read(&previous)?, b"copy");
    std::fs::remove_file(previous)?;
    prune_blob_cache_dir(dir.path(), 0, 0);
    assert!(!legacy.exists());
    Ok(())
}
