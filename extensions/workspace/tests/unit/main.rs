// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Focused unit tests for `om-ext-workspace` foundational layers:
//! path confinement (`cap-std`), O(1)-RAM `OutputSpool`, limits/contract invariants,
//! environment sanitization, and Linux Landlock/cgroup pure logic.

use std::path::Path;
use std::time::Duration;

use om_ext_workspace::env::build_sanitized_child_env;
use om_ext_workspace::{
    OutputSpool, SandboxMode, SpoolConfig, WorkspaceDir, WorkspaceError, WorkspaceLimits,
    WorkspaceMount, build_linux_sandbox_plan, detect_mime, parse_cgroup_oom_kill_count,
    sanitize_relative_path,
};

type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

#[test]
fn limits_default_to_non_blocking_unlimited_ceilings() {
    let limits = WorkspaceLimits::default();
    assert_eq!(limits.max_concurrent_procs, 0);
    assert_eq!(limits.max_yield_ms, 0);
    assert_eq!(limits.max_wait_ms, 0);
    assert_eq!(limits.max_blob_transfer_bytes, 0);
    assert_eq!(limits.max_proc_lifetime_secs, None);

    // Caller requesting 5 minutes yield is honored verbatim when max_yield_ms == 0.
    assert_eq!(
        limits.resolve_yield_duration(Some(300_000)),
        Duration::from_millis(300_000)
    );
    assert_eq!(limits.resolve_yield_duration(None), Duration::from_secs(20));

    // When an operator explicitly sets max_yield_ms > 0, it caps cleanly.
    let capped = WorkspaceLimits {
        max_yield_ms: 15_000,
        max_wait_ms: 5_000,
        ..WorkspaceLimits::default()
    };
    assert_eq!(
        capped.resolve_yield_duration(Some(60_000)),
        Duration::from_secs(15)
    );
    assert_eq!(
        capped.resolve_wait_duration(Some(30_000)),
        Duration::from_secs(5)
    );
}

#[test]
fn mount_spec_parsing_validates_group_names() -> TestResult {
    let parsed = WorkspaceMount::parse_spec("work_a=/tmp/work_a")?;
    assert_eq!(parsed.group, "work_a");
    assert_eq!(parsed.root, Path::new("/tmp/work_a"));

    assert!(WorkspaceMount::parse_spec("missing-equals").is_err());
    assert!(WorkspaceMount::parse_spec("kernel=/tmp/x").is_err());
    assert!(WorkspaceMount::parse_spec("bad__name=/tmp/x").is_err());
    assert!(WorkspaceMount::parse_spec("ws=   ").is_err());
    Ok(())
}

#[test]
fn child_env_sanitization_strips_secrets_and_preserves_safe_non_secret_pass_env() {
    let ambient = vec![
        ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
        ("OMACHINE_TOKEN".to_owned(), "secret-tok".to_owned()),
        ("OMACHINE_WORKSPACE_TOKEN".to_owned(), "ws-tok".to_owned()),
        ("OPENAI_API_KEY".to_owned(), "sk-123".to_owned()),
        ("AWS_SECRET_ACCESS_KEY".to_owned(), "aws-sec".to_owned()),
        ("LD_PRELOAD".to_owned(), "/tmp/evil.so".to_owned()),
        (
            "DYLD_INSERT_LIBRARIES".to_owned(),
            "/tmp/evil.dylib".to_owned(),
        ),
        ("AWS_REGION".to_owned(), "us-east-1".to_owned()),
        (
            "PIP_INDEX_URL".to_owned(),
            "https://pypi.internal/simple".to_owned(),
        ),
        ("UNLISTED_VAR".to_owned(), "ignored".to_owned()),
    ];

    let pass = vec![
        "AWS_REGION".to_owned(),
        "PIP_INDEX_URL".to_owned(),
        "OPENAI_API_KEY".to_owned(),
        "OMACHINE_TOKEN".to_owned(),
        "LD_PRELOAD".to_owned(),
    ];
    let sanitized = build_sanitized_child_env(ambient, &pass);

    assert_eq!(
        sanitized.get("PATH").map(String::as_str),
        Some("/usr/bin:/bin")
    );
    assert_eq!(
        sanitized.get("AWS_REGION").map(String::as_str),
        Some("us-east-1")
    );
    assert_eq!(
        sanitized.get("PIP_INDEX_URL").map(String::as_str),
        Some("https://pypi.internal/simple")
    );
    assert!(!sanitized.contains_key("OMACHINE_TOKEN"));
    assert!(!sanitized.contains_key("OMACHINE_WORKSPACE_TOKEN"));
    assert!(!sanitized.contains_key("OPENAI_API_KEY"));
    assert!(!sanitized.contains_key("AWS_SECRET_ACCESS_KEY"));
    assert!(!sanitized.contains_key("LD_PRELOAD"));
    assert!(!sanitized.contains_key("DYLD_INSERT_LIBRARIES"));
    assert!(!sanitized.contains_key("UNLISTED_VAR"));
}

#[test]
fn sanitize_relative_path_rejects_escapes_and_reserved_names() -> TestResult {
    assert_eq!(
        sanitize_relative_path("a/b/c.txt", false)?,
        Path::new("a/b/c.txt")
    );
    assert_eq!(sanitize_relative_path(".", true)?, Path::new(""));
    assert!(sanitize_relative_path(".", false).is_err());

    for bad in [
        "",
        "/etc/passwd",
        "\\Windows\\System32",
        "C:\\secret.txt",
        "C:secret.txt",
        "../outside",
        "a/../../outside",
        "bad\0name.txt",
        "CON",
        "nested/nul.txt",
        "aux.log",
        "COM1",
    ] {
        assert!(
            sanitize_relative_path(bad, false).is_err(),
            "expected '{bad}' to be rejected"
        );
    }
    Ok(())
}

#[test]
fn workspace_dir_atomic_write_read_and_symlink_confinement() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let ws_root = tmp.path().join("ws");
    let outside = tmp.path().join("secret.txt");
    std::fs::write(&outside, b"top-secret")?;

    let dir = WorkspaceDir::open(&ws_root)?;
    dir.write_file_atomic("nested/hello.txt", b"hello world", false)?;
    assert_eq!(
        dir.read_regular_file("nested/hello.txt", 0)?,
        b"hello world"
    );

    // Without overwrite=true, writing again fails cleanly.
    assert!(matches!(
        dir.write_file_atomic("nested/hello.txt", b"replaced", false),
        Err(WorkspaceError::PathViolation(_))
    ));
    dir.write_file_atomic("nested/hello.txt", b"replaced", true)?;
    assert_eq!(dir.read_regular_file("nested/hello.txt", 0)?, b"replaced");

    // Enforces explicit max_bytes when configured (> 0).
    assert!(matches!(
        dir.read_regular_file("nested/hello.txt", 4),
        Err(WorkspaceError::LimitExceeded(_))
    ));

    // Rejects directory reads as non-regular files.
    assert!(matches!(
        dir.read_regular_file("nested", 0),
        Err(WorkspaceError::PathViolation(_))
    ));

    // Symlink pointing outside workspace must be rejected by cap-std.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, ws_root.join("escape.txt"))?;
        assert!(dir.read_regular_file("escape.txt", 0).is_err());

        let outside_dir = tmp.path().join("outside_dir");
        std::fs::create_dir_all(&outside_dir)?;
        std::os::unix::fs::symlink(&outside_dir, ws_root.join("escape_dir"))?;
        assert!(dir.resolve_cwd(Some("escape_dir")).is_err());
    }

    let resolved_nested = dir.resolve_cwd(Some("nested"))?;
    assert!(resolved_nested.starts_with(dir.canonical_root()));
    Ok(())
}

#[test]
fn output_spool_strips_ansi_folds_cr_and_preserves_utf8_boundaries() {
    let spool = OutputSpool::new(SpoolConfig {
        ram_ring_bytes: 8 * 1024,
        head_preview_bytes: 2 * 1024,
        spool_path: None,
        max_spool_file_bytes: 0,
    });

    // ANSI colors + spinner CR overwrite + CRLF normalization.
    spool.push_raw(b"\x1b[32mStarting\x1b[0m\r\n10%\r50%\r100% done!\n");
    spool.push_raw("中文测试输出🚀\n".as_bytes());
    spool.flush_pending();

    let snap = spool.snapshot_inline(4096);
    assert_eq!(snap.truncated_bytes, 0);
    assert_eq!(snap.text, "Starting\n100% done!\n中文测试输出🚀\n");
}

#[test]
fn output_spool_stays_bounded_under_large_flood_and_tracks_incremental_cursor() {
    let spool = OutputSpool::new(SpoolConfig {
        ram_ring_bytes: 4 * 1024,
        head_preview_bytes: 1024,
        spool_path: None,
        max_spool_file_bytes: 0,
    });

    let line = "你好世界-0123456789-abcdef\n";
    for _ in 0..500 {
        spool.push_raw(line.as_bytes());
    }

    let snap = spool.snapshot_inline(1024);
    assert!(snap.truncated_bytes > 0);
    assert!(snap.text.contains("truncated"));
    assert!(snap.text.starts_with("你好世界"));

    // Incremental read skips wrapped bytes cleanly and advances cursor without repeating.
    let first = spool.read_incremental(2048);
    assert!(first.skipped_bytes > 0);
    assert!(!first.text.is_empty());

    let second = spool.read_incremental(2048);
    assert_eq!(second.skipped_bytes, 0);
    assert!(!second.text.is_empty());
    assert!(!second.has_more);

    let third = spool.read_incremental(2048);
    assert!(third.text.is_empty());
    assert!(!third.has_more);

    // Subsequent chunk arrives strictly after cursor.
    spool.push_raw(b"fresh-tail\n");
    let fourth = spool.read_incremental(2048);
    assert_eq!(fourth.text, "fresh-tail\n");
    assert_eq!(fourth.skipped_bytes, 0);
}

#[test]
fn linux_sandbox_plan_and_cgroup_oom_parser_work_cross_platform() {
    let plan = build_linux_sandbox_plan(
        "python3 app.py".to_owned(),
        Path::new("/workspace/sub").to_path_buf(),
        Path::new("/workspace"),
        Path::new("/tmp/om-spool/p1"),
        SandboxMode::Auto,
    );
    assert!(plan.enable_landlock);
    assert!(!plan.strict_landlock);
    assert!(plan.raise_oom_score_adj);
    assert!(
        plan.read_write_paths
            .contains(&Path::new("/workspace").to_path_buf())
    );
    assert!(
        plan.read_write_paths
            .contains(&Path::new("/tmp/om-spool/p1").to_path_buf())
    );
    assert!(
        plan.read_only_paths
            .contains(&Path::new("/usr").to_path_buf())
    );

    let disabled = build_linux_sandbox_plan(
        "echo hi".to_owned(),
        Path::new("/workspace").to_path_buf(),
        Path::new("/workspace"),
        Path::new("/tmp/om-spool/p2"),
        SandboxMode::None,
    );
    assert!(!disabled.enable_landlock);
    assert!(disabled.raise_oom_score_adj);

    let cgroup_sample = "low 0\nhigh 12\nmax 3\noom 1\noom_kill 2\noom_group_kill 0\n";
    assert_eq!(parse_cgroup_oom_kill_count(cgroup_sample), Some(2));
    assert_eq!(parse_cgroup_oom_kill_count("low 0\nhigh 0\n"), None);
}

#[test]
fn detect_mime_uses_magic_bytes_then_extensions_then_utf8_sniff() {
    let png = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
    assert_eq!(detect_mime(Path::new("chart.bin"), &png), "image/png");
    assert_eq!(
        detect_mime(Path::new("lib.rs"), b"fn main() {}"),
        "text/x-rust; charset=utf-8"
    );
    assert_eq!(
        detect_mime(Path::new("data.json"), b"{\"ok\":true}"),
        "application/json"
    );
    assert_eq!(
        detect_mime(Path::new("README"), b"plain utf-8 text"),
        "text/plain; charset=utf-8"
    );
    assert_eq!(
        detect_mime(Path::new("blob.unknown"), &[0x00, 0xFF, 0xFE, 0x01]),
        "application/octet-stream"
    );
}
