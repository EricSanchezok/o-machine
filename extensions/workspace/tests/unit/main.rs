// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Focused unit tests for `om-ext-workspace` foundational layers:
//! path confinement (`cap-std`), O(1)-RAM `OutputSpool` + per-stream `CrFolder`,
//! interactive prompt idle-flushing, limits/contract invariants, environment sanitization,
//! and Linux Landlock file-vs-dir / cgroup pure logic.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use om_ext_workspace::env::{
    build_sanitized_child_env, resolve_default_skills_dir_from, resolve_default_spool_dir_from,
};
use om_ext_workspace::path::sanitize_relative_path;
use om_ext_workspace::platform::{
    LandlockRuleKind, build_linux_sandbox_plan, classify_landlock_rule, parse_cgroup_oom_kill_count,
};
use om_ext_workspace::{
    CrFolder, OutputSpool, SandboxMode, SpoolConfig, WorkspaceDir, WorkspaceError, WorkspaceLimits,
    WorkspaceMount, detect_mime,
};
use tokio::io::AsyncWriteExt as _;

type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

#[test]
fn limits_default_to_non_blocking_unlimited_ceilings() {
    let limits = WorkspaceLimits::default();
    assert_eq!(limits.max_concurrent_procs, 0);
    assert_eq!(limits.max_yield_ms, 0);
    assert_eq!(limits.max_wait_ms, 0);
    assert_eq!(limits.max_blob_transfer_bytes, 0);
    assert_eq!(limits.max_proc_lifetime_secs, None);

    assert_eq!(
        limits.resolve_yield_duration(Some(300_000)),
        Duration::from_millis(300_000)
    );
    assert_eq!(limits.resolve_yield_duration(None), Duration::from_secs(20));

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

    assert!(matches!(
        dir.write_file_atomic("nested/hello.txt", b"replaced", false),
        Err(WorkspaceError::PathViolation(_))
    ));
    dir.write_file_atomic("nested/hello.txt", b"replaced", true)?;
    assert_eq!(dir.read_regular_file("nested/hello.txt", 0)?, b"replaced");

    assert!(matches!(
        dir.read_regular_file("nested/hello.txt", 4),
        Err(WorkspaceError::LimitExceeded(_))
    ));

    assert!(matches!(
        dir.read_regular_file("nested", 0),
        Err(WorkspaceError::PathViolation(_))
    ));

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
fn cr_folder_and_output_spool_strip_ansi_fold_cr_and_isolate_streams() {
    let spool = OutputSpool::new(SpoolConfig {
        ram_ring_bytes: 8 * 1024,
        head_preview_bytes: 2 * 1024,
        spool_path: None,
        max_spool_file_bytes: 0,
    });

    // Separate per-stream CrFolders prevent stderr bare `\r` from clobbering stdout partial line.
    let mut stdout_cr = CrFolder::new();
    let mut stderr_cr = CrFolder::new();

    let s1 = stdout_cr.push(b"\x1b[32mStarting\x1b[0m\r\nhello ");
    let e1 = stderr_cr.push(b"10%\r50%\r100% done!\n");
    let s2 = stdout_cr.push("world 中文🚀\n".as_bytes());
    spool.push_folded(&s1);
    spool.push_folded(&e1);
    spool.push_folded(&s2);
    spool.push_folded(&stdout_cr.flush());
    spool.push_folded(&stderr_cr.flush());

    let snap = spool.snapshot_inline(4096);
    assert_eq!(snap.truncated_bytes, 0);
    assert_eq!(snap.text, "Starting\n100% done!\nhello world 中文🚀\n");
}

#[tokio::test]
async fn drain_stream_flushes_newline_free_interactive_prompt_on_idle() -> TestResult {
    let spool = Arc::new(OutputSpool::new(SpoolConfig {
        ram_ring_bytes: 4 * 1024,
        head_preview_bytes: 1024,
        spool_path: None,
        max_spool_file_bytes: 0,
    }));
    let (mut writer, reader) = tokio::io::duplex(256);
    let drain_task = tokio::spawn(Arc::clone(&spool).drain_stream(reader, None));

    let notify = spool.notifier();
    let waiter = notify.notified();
    let started = Instant::now();
    // Write an interactive prompt without trailing `\n` and keep the pipe open.
    writer.write_all(b">>> ").await?;
    writer.flush().await?;

    tokio::time::timeout(Duration::from_millis(500), waiter).await?;
    assert!(
        started.elapsed() < Duration::from_millis(400),
        "interactive prompt should idle-flush promptly"
    );
    assert!(spool.has_unread());
    let slice = spool.read_incremental(1024);
    assert_eq!(slice.text, ">>> ");
    assert!(!spool.has_unread());

    drop(writer);
    drain_task.await?;
    Ok(())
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
        spool.push_folded(line.as_bytes());
    }

    let snap = spool.snapshot_inline(1024);
    assert!(snap.truncated_bytes > 0);
    assert!(snap.text.contains("truncated"));
    assert!(snap.text.starts_with("你好世界"));

    let first = spool.read_incremental(2048);
    assert!(first.skipped_bytes > 0);
    assert_ne!(first.text, "");

    let second = spool.read_incremental(2048);
    assert_eq!(second.skipped_bytes, 0);
    assert_ne!(second.text, "");
    assert!(!second.has_more);

    let third = spool.read_incremental(2048);
    assert_eq!(third.text, "");
    assert!(!third.has_more);
    assert!(!spool.has_unread());

    spool.push_folded(b"fresh-tail\n");
    assert!(spool.has_unread());
    let fourth = spool.read_incremental(2048);
    assert_eq!(fourth.text, "fresh-tail\n");
    assert_eq!(fourth.skipped_bytes, 0);
}

#[test]
fn linux_sandbox_plan_landlock_rule_classification_and_cgroup_parser() {
    assert_eq!(
        classify_landlock_rule(true, false),
        LandlockRuleKind::ReadOnlyDir
    );
    assert_eq!(
        classify_landlock_rule(false, false),
        LandlockRuleKind::ReadOnlyFile
    );
    assert_eq!(
        classify_landlock_rule(true, true),
        LandlockRuleKind::ReadWriteDir
    );
    // Non-directory files like `/dev/null` must map to ReadWriteFile (AccessFs::from_file)
    // so Linux `landlock_add_rule` never rejects them with `EINVAL`.
    assert_eq!(
        classify_landlock_rule(false, true),
        LandlockRuleKind::ReadWriteFile
    );

    let plan = build_linux_sandbox_plan(
        "python3 app.py".to_owned(),
        Path::new("/workspace/sub").to_path_buf(),
        Path::new("/workspace"),
        Path::new("/tmp/om-spool/p1"),
        Some(Path::new("/var/lib/om-skills")),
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
        !plan
            .read_write_paths
            .contains(&Path::new("/var/lib/om-skills").to_path_buf()),
        "skills_dir must NEVER be mounted read-write in Linux Landlock"
    );
    assert!(
        plan.read_only_paths
            .contains(&Path::new("/var/lib/om-skills").to_path_buf()),
        "skills_dir must be explicitly mounted read-only in Linux Landlock"
    );
    assert!(
        plan.read_only_paths
            .contains(&Path::new("/usr").to_path_buf())
    );
    assert!(
        !plan
            .read_only_paths
            .contains(&Path::new("/var/lib").to_path_buf()),
        "/var/lib must not be blanket-exposed read-only to sandboxed children"
    );

    let disabled = build_linux_sandbox_plan(
        "echo hi".to_owned(),
        Path::new("/workspace").to_path_buf(),
        Path::new("/workspace"),
        Path::new("/tmp/om-spool/p2"),
        None,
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

#[test]
fn default_spool_dir_prefers_xdg_or_home_outside_shared_tmp() {
    let fallback = Path::new("/tmp");

    let from_state = resolve_default_spool_dir_from(
        |k| match k {
            "XDG_STATE_HOME" => Some("/home/ws/.local/state".to_owned()),
            "HOME" => Some("/home/ws".to_owned()),
            _ => None,
        },
        fallback,
    );
    assert_eq!(
        from_state,
        Path::new("/home/ws/.local/state/om-ext-workspace/spools")
    );

    let from_cache = resolve_default_spool_dir_from(
        |k| match k {
            "XDG_CACHE_HOME" => Some("/var/cache/ws".to_owned()),
            "HOME" => Some("/home/ws".to_owned()),
            _ => None,
        },
        fallback,
    );
    assert_eq!(
        from_cache,
        Path::new("/var/cache/ws/om-ext-workspace/spools")
    );

    let from_home =
        resolve_default_spool_dir_from(|k| (k == "HOME").then(|| "/home/ws".to_owned()), fallback);
    assert_eq!(
        from_home,
        Path::new("/home/ws/.cache/om-ext-workspace/spools")
    );

    let from_fallback = resolve_default_spool_dir_from(|_| None, fallback);
    assert_eq!(from_fallback, Path::new("/tmp/om-ext-workspace/spools"));

    let skills_from_state = resolve_default_skills_dir_from(
        |k| (k == "XDG_STATE_HOME").then(|| "/home/ws/.local/state".to_owned()),
        fallback,
    );
    assert_eq!(
        skills_from_state,
        Path::new("/home/ws/.local/state/om-ext-workspace/skills")
    );
    assert_eq!(
        resolve_default_skills_dir_from(|_| None, fallback),
        Path::new("/tmp/om-ext-workspace/skills")
    );
}

#[test]
fn workspace_dir_collect_skill_tree_filters_git_preserves_exec_and_rejects_symlinks() -> TestResult
{
    let tmp = tempfile::tempdir()?;
    let ws_root = tmp.path().join("ws");
    let skill = ws_root.join("my-skill");
    std::fs::create_dir_all(skill.join("scripts"))?;
    std::fs::create_dir_all(skill.join(".git"))?;
    std::fs::write(skill.join("SKILL.md"), "# My Skill\n")?;
    std::fs::write(skill.join("scripts/run.sh"), "#!/bin/sh\necho hi\n")?;
    std::fs::write(skill.join(".git/HEAD"), "ref: refs/heads/main\n")?;
    std::fs::write(skill.join(".DS_Store"), b"junk")?;
    std::fs::write(ws_root.join("single.md"), "# Single\n")?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(
            skill.join("scripts/run.sh"),
            std::fs::Permissions::from_mode(0o755),
        )?;
    }

    let dir = WorkspaceDir::open(&ws_root)?;
    let files = dir.collect_skill_tree("my-skill", 64, 1024 * 1024)?;
    let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, vec!["SKILL.md", "scripts/run.sh"]);
    #[cfg(unix)]
    assert!(files[1].executable);
    assert!(!files[0].executable);

    let single = dir.collect_skill_tree("single.md", 64, 1024 * 1024)?;
    assert_eq!(single.len(), 1);
    assert_eq!(single[0].path, "SKILL.md");

    #[cfg(unix)]
    {
        let outside = tmp.path().join("secret.txt");
        std::fs::write(&outside, b"secret")?;
        std::os::unix::fs::symlink(&outside, skill.join("leak.txt"))?;
        assert!(matches!(
            dir.collect_skill_tree("my-skill", 64, 1024 * 1024),
            Err(WorkspaceError::PathViolation(_))
        ));
    }
    Ok(())
}

#[test]
fn snapshot_inline_and_advance_cursor_hands_off_cleanly() {
    let spool = OutputSpool::new(SpoolConfig {
        ram_ring_bytes: 4 * 1024,
        head_preview_bytes: 1024,
        spool_path: None,
        max_spool_file_bytes: 0,
    });

    spool.push_folded(b"phase-1\n");
    let snap = spool.snapshot_inline_and_advance_cursor(1024);
    assert_eq!(snap.text, "phase-1\n");
    assert!(!spool.has_unread());

    spool.push_folded(b"phase-2\n");
    assert!(spool.has_unread());
    let next = spool.read_incremental(1024);
    assert_eq!(next.text, "phase-2\n");
    assert!(!spool.has_unread());
}
