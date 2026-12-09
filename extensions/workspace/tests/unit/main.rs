// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Focused unit tests for `om-ext-workspace` foundational layers:
//! path confinement (`cap-std`), O(1)-RAM `OutputSpool` + per-stream `CrFolder`,
//! interactive prompt idle-flushing, limits/contract invariants, environment sanitization,
//! and Linux Landlock file-vs-dir / cgroup pure logic.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use om_ext_workspace::env::{
    build_sanitized_child_env, resolve_default_skills_dir_from, resolve_default_spool_dir_from,
};
use om_ext_workspace::path::sanitize_relative_path;
use om_ext_workspace::platform::{
    LaunchSpec, active_shell, build_linux_sandbox_plan, parse_cgroup_oom_kill_count,
};
use om_ext_workspace::{
    CrFolder, DEFAULT_WORKSPACE_CONTROL_NAMESPACE, MirrorProfile, OutputSpool, SandboxMode,
    SpoolConfig, TOOL_EXEC, TOOL_PROC, WorkspaceConfig, WorkspaceDir, WorkspaceError,
    WorkspaceLimits, WorkspaceManager, WorkspaceMount, apply_mirror_defaults, detect_mime,
    probe_workspace, select_mirror_profile,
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
            "UV_DEFAULT_INDEX".to_owned(),
            "https://mirrors.aliyun.com/pypi/simple/".to_owned(),
        ),
        ("UV_PYTHON_PREFERENCE".to_owned(), "system".to_owned()),
        (
            "NPM_CONFIG_REGISTRY".to_owned(),
            "https://registry.npmmirror.com".to_owned(),
        ),
        ("HF_ENDPOINT".to_owned(), "https://hf-mirror.com".to_owned()),
        (
            "PIP_INDEX_URL".to_owned(),
            "https://pypi.internal/simple".to_owned(),
        ),
        ("UNLISTED_VAR".to_owned(), "ignored".to_owned()),
    ];

    let pass = vec![
        "AWS_REGION".to_owned(),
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
        sanitized.get("UV_DEFAULT_INDEX").map(String::as_str),
        Some("https://mirrors.aliyun.com/pypi/simple/")
    );
    assert_eq!(
        sanitized.get("UV_PYTHON_PREFERENCE").map(String::as_str),
        Some("system")
    );
    assert_eq!(
        sanitized.get("NPM_CONFIG_REGISTRY").map(String::as_str),
        Some("https://registry.npmmirror.com")
    );
    assert_eq!(
        sanitized.get("HF_ENDPOINT").map(String::as_str),
        Some("https://hf-mirror.com")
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
fn linux_sandbox_plan_and_cgroup_parser() {
    let spec = LaunchSpec {
        command: "python3 app.py".to_owned(),
        cwd: Path::new("/workspace/sub").to_path_buf(),
        workspace_root: Path::new("/workspace").to_path_buf(),
        home_dir: Path::new("/var/tmp/om-spool/ws/home").to_path_buf(),
        temp_dir: Path::new("/var/tmp/om-spool/ws/tmp/p1").to_path_buf(),
        spool_logs_dir: Some(Path::new("/var/tmp/om-spool/ws/logs").to_path_buf()),
        skills_dir: Some(Path::new("/var/lib/om-skills").to_path_buf()),
        env: BTreeMap::new(),
        pipe_stdin: false,
        sandbox_mode: SandboxMode::Auto,
        self_exe: None,
    };
    let plan = build_linux_sandbox_plan(&spec);
    assert!(plan.enable_landlock);
    assert!(!plan.strict_landlock);
    assert!(plan.raise_oom_score_adj);
    assert!(
        plan.read_write_paths
            .contains(&Path::new("/workspace").to_path_buf())
    );
    assert!(
        plan.read_write_paths
            .contains(&Path::new("/var/tmp/om-spool/ws/home").to_path_buf()),
        "mount-scoped persistent home_dir must be read-write in Linux Landlock"
    );
    assert!(
        plan.read_write_paths
            .contains(&Path::new("/var/tmp/om-spool/ws/tmp/p1").to_path_buf())
    );
    assert!(
        plan.read_only_paths
            .contains(&Path::new("/var/tmp/om-spool/ws/logs").to_path_buf()),
        "mount-scoped spool_logs_dir must be mounted read-only so truncated spool_path is readable"
    );
    assert!(
        !plan
            .read_write_paths
            .contains(&Path::new("/var/tmp/om-spool/ws/logs").to_path_buf()),
        "spool_logs_dir must NEVER be writable by child commands"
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
    for forbidden_broad_dir in ["/var/lib", "/var/tmp", "/var/tmp/om-spool"] {
        let path = Path::new(forbidden_broad_dir).to_path_buf();
        assert!(
            !plan.read_only_paths.contains(&path) && !plan.read_write_paths.contains(&path),
            "{forbidden_broad_dir} must not be blanket-exposed to sandboxed children"
        );
    }

    let disabled = build_linux_sandbox_plan(&LaunchSpec {
        command: "echo hi".to_owned(),
        cwd: Path::new("/workspace").to_path_buf(),
        workspace_root: Path::new("/workspace").to_path_buf(),
        home_dir: Path::new("/var/tmp/om-spool/ws/home").to_path_buf(),
        temp_dir: Path::new("/var/tmp/om-spool/ws/tmp/p2").to_path_buf(),
        spool_logs_dir: None,
        skills_dir: None,
        env: BTreeMap::new(),
        pipe_stdin: false,
        sandbox_mode: SandboxMode::None,
        self_exe: None,
    });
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

fn create_fake_tool(dir: &Path, name: &str, executable: bool) -> TestResult {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let path = dir.join(name);
        std::fs::write(&path, "#!/bin/sh\n")?;
        let mode = if executable { 0o755 } else { 0o644 };
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))?;
    }
    #[cfg(windows)]
    {
        let filename = if executable {
            format!("{name}.exe")
        } else {
            format!("{name}.txt")
        };
        std::fs::write(dir.join(filename), b"")?;
    }
    Ok(())
}

#[test]
fn probe_workspace_detects_git_manifests_guidance_and_path_tools() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let ws = tmp.path().join("my-rust-app");
    let fake_bin = tmp.path().join("bin");
    std::fs::create_dir_all(ws.join(".git"))?;
    std::fs::create_dir_all(&fake_bin)?;
    std::fs::write(ws.join("AGENTS.md"), "# Agents\n")?;
    std::fs::write(ws.join("README.md"), "# Readme\n")?;
    std::fs::write(ws.join("Cargo.toml"), "[package]\nname = \"demo\"\n")?;
    std::fs::write(ws.join("Makefile"), "all:\n")?;

    create_fake_tool(&fake_bin, "rg", true)?;
    create_fake_tool(&fake_bin, "fd", false)?;
    create_fake_tool(&fake_bin, "fdfind", true)?;
    create_fake_tool(&fake_bin, "sg", true)?;
    create_fake_tool(&fake_bin, "jq", true)?;
    create_fake_tool(&fake_bin, "sqlite3", true)?;
    create_fake_tool(&fake_bin, "uvx", true)?;
    create_fake_tool(&fake_bin, "npx", true)?;
    create_fake_tool(&fake_bin, "tmux", true)?;

    let mut env = BTreeMap::new();
    env.insert("PATH".to_owned(), fake_bin.display().to_string());

    let probe = probe_workspace(&ws, &env);
    assert_eq!(probe.root_name, "my-rust-app");
    assert_eq!(probe.shell, active_shell());
    assert!(probe.is_git_repo);
    assert_eq!(probe.guidance_files, vec!["AGENTS.md", "README.md"]);
    assert_eq!(probe.agent_guidance_files(), vec!["AGENTS.md"]);
    assert_eq!(probe.manifests, vec!["Cargo.toml", "Makefile"]);
    assert_eq!(probe.project_tags(), vec!["git", "rust"]);
    assert_eq!(
        probe.available_tools,
        vec!["rg", "fdfind", "jq", "sqlite3", "uvx", "npx", "tmux"]
    );
    Ok(())
}

#[test]
fn select_mirror_profile_handles_global_cn_degraded_and_offline_cases() {
    // Fast global upstream always stays Global.
    assert_eq!(
        select_mirror_profile(
            Some(Duration::from_millis(80)),
            Some(Duration::from_millis(20))
        ),
        MirrorProfile::Global
    );
    // Global blocked/timed out while CN is reachable selects Cn.
    assert_eq!(
        select_mirror_profile(None, Some(Duration::from_millis(45))),
        MirrorProfile::Cn
    );
    // Global severely degraded (>600ms and >3x slower than CN) selects Cn.
    assert_eq!(
        select_mirror_profile(
            Some(Duration::from_millis(1_200)),
            Some(Duration::from_millis(40))
        ),
        MirrorProfile::Cn
    );
    // Moderately slow global (not 3x slower than CN) stays Global.
    assert_eq!(
        select_mirror_profile(
            Some(Duration::from_millis(700)),
            Some(Duration::from_millis(300))
        ),
        MirrorProfile::Global
    );
    // Completely offline / air-gapped defaults safely to Global.
    assert_eq!(select_mirror_profile(None, None), MirrorProfile::Global);
}

#[test]
fn apply_mirror_defaults_respects_explicit_operator_overrides() {
    let mut global_env = BTreeMap::new();
    apply_mirror_defaults(&mut global_env, MirrorProfile::Global);
    assert_eq!(global_env, BTreeMap::new());

    let mut cn_env = BTreeMap::new();
    cn_env.insert(
        "NPM_CONFIG_REGISTRY".to_owned(),
        "https://npm.corp.internal".to_owned(),
    );
    cn_env.insert(
        "UV_INDEX_URL".to_owned(),
        "https://pypi.corp.internal/simple".to_owned(),
    );
    apply_mirror_defaults(&mut cn_env, MirrorProfile::Cn);

    // Explicit overrides win and UV_INDEX_URL suppresses conflicting UV_DEFAULT_INDEX injection.
    assert_eq!(
        cn_env.get("NPM_CONFIG_REGISTRY").map(String::as_str),
        Some("https://npm.corp.internal")
    );
    assert!(!cn_env.contains_key("UV_DEFAULT_INDEX"));
    // Unset keys get China mirror defaults.
    assert_eq!(
        cn_env.get("UV_PYTHON_INSTALL_MIRROR").map(String::as_str),
        Some("https://registry.npmmirror.com/-/binary/python-build-standalone/")
    );
    assert_eq!(
        cn_env.get("PIP_INDEX_URL").map(String::as_str),
        Some("https://mirrors.aliyun.com/pypi/simple/")
    );
    assert_eq!(
        cn_env.get("GOPROXY").map(String::as_str),
        Some("https://goproxy.cn,direct")
    );
    assert_eq!(
        cn_env.get("HF_ENDPOINT").map(String::as_str),
        Some("https://hf-mirror.com")
    );

    // Fresh map without UV_INDEX_URL receives UV_DEFAULT_INDEX too.
    let mut fresh_cn = BTreeMap::new();
    apply_mirror_defaults(&mut fresh_cn, MirrorProfile::Cn);
    assert_eq!(
        fresh_cn.get("UV_DEFAULT_INDEX").map(String::as_str),
        Some("https://mirrors.aliyun.com/pypi/simple/")
    );
}

#[test]
fn capability_groups_surface_workspace_probe_and_frontier_contracts() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let ws = tmp.path().join("o-machine-demo");
    let spool_dir = tmp.path().join("spools");
    let fake_bin = tmp.path().join("bin");
    std::fs::create_dir_all(ws.join(".git"))?;
    std::fs::create_dir_all(&fake_bin)?;
    std::fs::write(ws.join("AGENTS.md"), "# Instructions\n")?;
    std::fs::write(ws.join("Cargo.toml"), "[workspace]\n")?;
    create_fake_tool(&fake_bin, "rg", true)?;
    create_fake_tool(&fake_bin, "jq", true)?;

    let mut child_env = BTreeMap::new();
    child_env.insert("PATH".to_owned(), fake_bin.display().to_string());

    let manager = WorkspaceManager::new(WorkspaceConfig {
        mounts: vec![WorkspaceMount::new("repo", &ws, None)?],
        spool_dir,
        skills_dir: None,
        omachine: None,
        allow_skill_write: false,
        child_env,
        mirror_profile: MirrorProfile::Global,
        sandbox_mode: SandboxMode::None,
        self_exe: None,
        reap_on_bot_close: true,
        control_namespace: Some(DEFAULT_WORKSPACE_CONTROL_NAMESPACE.to_owned()),
        limits: WorkspaceLimits::default(),
    })?;

    assert_eq!(
        manager.workspace_status().mirror_profile,
        MirrorProfile::Global
    );
    let groups = manager.capability_groups();
    assert_eq!(groups.len(), 1);
    let group = &groups[0];
    assert_eq!(group.name, "repo");

    let claim = group.claim.as_deref().unwrap_or("");
    assert!(
        claim.contains("o-machine-demo [git, rust]"),
        "default Zone 0B claim should identify root basename and project tags: {claim}"
    );

    let instructions = group.instructions.as_deref().unwrap_or("");
    assert!(
        instructions.contains(active_shell()),
        "Zone B0C instructions must disclose active shell: {instructions}"
    );
    assert!(
        instructions.contains("read AGENTS.md before modifying code"),
        "Zone B0C instructions must remind Bots to read AGENTS.md when present: {instructions}"
    );
    assert!(
        instructions.contains("Available CLI tools on PATH: rg, jq"),
        "Zone B0C instructions must surface detected PATH tools: {instructions}"
    );
    assert!(
        instructions.contains("Persistent `$HOME`"),
        "Zone B0C instructions must document persistent mount $HOME: {instructions}"
    );
    assert!(
        !instructions.contains("Mainland China mirror profile"),
        "Global mirror profile should not emit CN mirror note: {instructions}"
    );
    assert!(group.entries.iter().any(|spec| spec.name == TOOL_EXEC));
    assert!(group.entries.iter().any(|spec| spec.name == TOOL_PROC));
    Ok(())
}

#[test]
fn capability_groups_surface_cn_mirror_profile_in_status_and_instructions() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let ws = tmp.path().join("cn-workspace");
    std::fs::create_dir_all(&ws)?;

    let manager = WorkspaceManager::new(WorkspaceConfig {
        mounts: vec![WorkspaceMount::new("ws", &ws, None)?],
        spool_dir: tmp.path().join("spools"),
        skills_dir: None,
        omachine: None,
        allow_skill_write: false,
        child_env: BTreeMap::new(),
        mirror_profile: MirrorProfile::Cn,
        sandbox_mode: SandboxMode::None,
        self_exe: None,
        reap_on_bot_close: true,
        control_namespace: Some(DEFAULT_WORKSPACE_CONTROL_NAMESPACE.to_owned()),
        limits: WorkspaceLimits::default(),
    })?;

    assert_eq!(manager.workspace_status().mirror_profile, MirrorProfile::Cn);
    let groups = manager.capability_groups();
    let instructions = groups[0].instructions.as_deref().unwrap_or("");
    assert!(
        instructions.contains("Mainland China mirror profile active"),
        "Cn mirror profile should disclose auto-configured mirrors in Zone B0C: {instructions}"
    );
    Ok(())
}

#[cfg(feature = "client")]
#[test]
fn workspace_cli_formatters_cover_durations_oom_signals_and_owners() -> TestResult {
    use om_ext_workspace::ProcessState;
    use om_ext_workspace::cli::ui::{
        format_actor_owner, format_duration_ms, format_process_exit, format_process_state,
    };
    use proto::{Actor, BotId, ExtensionId, SourceId};

    assert_eq!(format_duration_ms(0), "0ms");
    assert_eq!(format_duration_ms(45), "45ms");
    assert_eq!(format_duration_ms(2_025), "2.0s");
    assert_eq!(format_duration_ms(41_141), "41.1s");
    assert_eq!(format_duration_ms(120_000), "2m");
    assert_eq!(format_duration_ms(125_000), "2m 5s");
    assert_eq!(format_duration_ms(3_600_000), "1h");
    assert_eq!(format_duration_ms(4_320_000), "1h 12m");

    assert_eq!(
        format_process_state(ProcessState::Running, false),
        "running"
    );
    assert_eq!(format_process_state(ProcessState::Exited, false), "exited");
    assert_eq!(format_process_state(ProcessState::Killed, false), "killed");
    assert_eq!(
        format_process_state(ProcessState::Killed, true),
        "killed (oom)"
    );

    assert_eq!(format_process_exit(Some(0), None, false), "0");
    assert_eq!(format_process_exit(Some(1), None, false), "1");
    assert_eq!(format_process_exit(None, Some(15), false), "sig 15");
    assert_eq!(format_process_exit(None, Some(9), true), "OOM");
    assert_eq!(format_process_exit(None, None, false), "-");

    assert_eq!(format_actor_owner(&Actor::Foreground), "foreground");
    let named_bot = Actor::Bot {
        id: BotId::new("bot_1796638952679_1")?,
        name: "ws-verifier".to_owned(),
        role: None,
        hop: 0,
    };
    assert_eq!(
        format_actor_owner(&named_bot),
        "ws-verifier (bot_1796638952679_1)"
    );
    let unnamed_bot = Actor::Bot {
        id: BotId::new("bot_anon_1")?,
        name: "   ".to_owned(),
        role: None,
        hop: 0,
    };
    assert_eq!(format_actor_owner(&unnamed_bot), "bot:bot_anon_1");
    let ext = Actor::Extension {
        id: ExtensionId::new("workspace")?,
    };
    assert_eq!(format_actor_owner(&ext), "ext:workspace");
    let ctrl = Actor::Control {
        source_id: SourceId::new("cli:admin")?,
    };
    assert_eq!(format_actor_owner(&ctrl), "control:cli:admin");
    Ok(())
}

#[cfg(feature = "client")]
#[test]
fn workspace_cli_renders_status_card_mounts_and_sync_warnings() {
    use host::theme::ColorMode;
    use om_ext_workspace::cli::ui::render_workspace_status;
    use om_ext_workspace::{
        SandboxLevel, SandboxReport, WorkspaceMountStatus, WorkspaceStatusReport,
    };

    let report = WorkspaceStatusReport {
        sandbox: SandboxReport {
            os: "linux".to_owned(),
            arch: "aarch64".to_owned(),
            requested_mode: SandboxMode::Auto,
            effective_level: SandboxLevel::LinuxLandlock,
            landlock_active: true,
            oom_score_adj_active: true,
            note: "Linux Landlock LSM active".to_owned(),
        },
        mirror_profile: MirrorProfile::Global,
        config_revision: 3,
        reap_on_bot_close: true,
        limits: WorkspaceLimits::default(),
        spool_dir: "/var/tmp/om-spool".to_owned(),
        skills_dir: Some("/var/lib/om-workspace/skills".to_owned()),
        synced_root_sha256: Some("sha256:5be7d7e5d71aeb0095ed9ba1bc59".to_owned()),
        synced_skills: 1,
        allow_skill_write: false,
        last_skill_sync_error: Some("transient timeout".to_owned()),
        mounts: vec![WorkspaceMountStatus {
            group: "ws".to_owned(),
            root: "/workspace".to_owned(),
            running_procs: 1,
            exited_procs: 3,
            probe: Some(om_ext_workspace::WorkspaceMountProbe {
                root_name: "workspace".to_owned(),
                shell: "/bin/bash".to_owned(),
                is_git_repo: true,
                project_tags: vec!["git".to_owned(), "rust".to_owned()],
                guidance_files: vec!["AGENTS.md".to_owned()],
                manifests: vec!["Cargo.toml".to_owned()],
                available_tools: vec!["rg".to_owned(), "git".to_owned(), "cargo".to_owned()],
            }),
        }],
        running_procs: 1,
        exited_procs: 3,
    };

    let styled = render_workspace_status(&report, ColorMode::Enabled, Some(120));
    assert!(styled.contains("linux_landlock"));
    assert!(styled.contains("transient timeout"));
    assert!(styled.contains("/workspace"));
    assert!(styled.contains("/bin/bash"));
    assert!(styled.contains("Config Rev"));

    let plain = render_workspace_status(&report, ColorMode::Plain, Some(120));
    assert!(!plain.contains("\x1b["));
    assert!(!plain.contains('╭'));
    assert!(plain.contains("transient timeout"));
    assert!(plain.contains("/workspace"));
    assert!(plain.contains("rg git cargo"));
}

#[cfg(feature = "client")]
#[test]
fn workspace_cli_renders_procs_and_kill_across_widths_and_plain_mode() -> TestResult {
    use host::theme::ColorMode;
    use om_ext_workspace::cli::ui::{render_workspace_kill, render_workspace_procs};
    use om_ext_workspace::{ProcessState, ProcessSummary, WorkspaceKillReport};
    use proto::{Actor, BotId};

    let empty = render_workspace_procs(&[], ColorMode::Plain, Some(100));
    assert!(!empty.contains("\x1b["));
    assert!(empty.contains("No active or retained"));

    let long_cmd = "echo step1\npython3 -c 'print(1234567890)' && uv run --with tabulate python script.py --verbose";
    let procs = vec![
        ProcessSummary {
            group: "ws".to_owned(),
            proc_id: "p5".to_owned(),
            owner: Actor::Bot {
                id: BotId::new("bot_1796638952679_1")?,
                name: "ws-verifier".to_owned(),
                role: None,
                hop: 0,
            },
            pid: Some(190),
            command: long_cmd.to_owned(),
            cwd: ".".to_owned(),
            state: ProcessState::Killed,
            exit_code: None,
            signal: Some(15),
            oom_killed: false,
            elapsed_ms: 41_141,
            silent_for_ms: 0,
            total_output_bytes: 0,
            dropped_bytes: 0,
            stdin_open: false,
            spool_path: None,
        },
        ProcessSummary {
            group: "ws".to_owned(),
            proc_id: "p2".to_owned(),
            owner: Actor::Foreground,
            pid: None,
            command: "python3 heavy.py".to_owned(),
            cwd: ".".to_owned(),
            state: ProcessState::Killed,
            exit_code: None,
            signal: Some(9),
            oom_killed: true,
            elapsed_ms: 2_025,
            silent_for_ms: 0,
            total_output_bytes: 0,
            dropped_bytes: 0,
            stdin_open: false,
            spool_path: None,
        },
    ];

    let wide = render_workspace_procs(&procs, ColorMode::Enabled, Some(160));
    assert!(wide.contains("ws-verifier (bot_1796638952679_1)"));
    assert!(wide.contains("OOM"));
    assert!(
        !wide.contains("--verbose"),
        "long command tail should be truncated"
    );

    // Narrow split pane keeps proc ID and owner intact without truncating identifiers.
    let narrow = render_workspace_procs(&procs, ColorMode::Enabled, Some(64));
    assert!(narrow.contains("p5"));
    assert!(narrow.contains("ws-verifier (bot_1796638952679_1)"));

    let kill_ok = render_workspace_kill(
        &WorkspaceKillReport {
            killed: vec!["p5".to_owned()],
        },
        ColorMode::Plain,
    );
    assert!(kill_ok.contains("p5") && !kill_ok.contains("\x1b["));

    let kill_none = render_workspace_kill(
        &WorkspaceKillReport { killed: Vec::new() },
        ColorMode::Plain,
    );
    assert!(kill_none.contains("No matching") && !kill_none.contains("\x1b["));
    Ok(())
}

#[test]
fn workspace_manifest_declares_valid_permissions_signals_and_hot_config() -> TestResult {
    let manifest = host::extension::parse_extension_manifest(include_str!("../../extension.toml"))?;
    let ext_id = manifest.default_extension_id()?;
    assert_eq!(manifest.extension.package.as_str(), "omachine/workspace");
    assert_eq!(ext_id.as_str(), "workspace");
    assert!(manifest.permissions.control_provide.contains("$self"));
    assert!(manifest.permissions.signal_emit.contains("$self"));
    assert_eq!(manifest.config.reload, proto::ConfigReloadMode::Hot);
    assert_eq!(
        manifest.config.test_action.as_deref(),
        Some("$self.test_config")
    );
    assert_eq!(
        manifest.config.resolve_test_action(&ext_id)?.as_deref(),
        Some("workspace.test_config")
    );
    assert_eq!(manifest.config.fields.len(), 9);
    Ok(())
}

#[test]
fn workspace_runtime_config_parses_snapshots_and_rejects_invalid_bounds() -> TestResult {
    use om_ext_workspace::{
        CONFIG_KEY_ALLOW_SKILL_WRITE, CONFIG_KEY_DEFAULT_YIELD_MS, CONFIG_KEY_EXITED_TTL_SECS,
        CONFIG_KEY_MAX_CONCURRENT_PROCS, CONFIG_KEY_MAX_PROC_LIFETIME_SECS, CONFIG_KEY_MIRROR_MODE,
        CONFIG_KEY_SANDBOX_MODE, MirrorMode, WorkspaceRuntimeConfig,
    };
    use proto::ExtensionConfigSnapshot;

    let fallback = WorkspaceRuntimeConfig::default();
    let empty_snap = ExtensionConfigSnapshot::default();
    assert_eq!(
        WorkspaceRuntimeConfig::from_snapshot(&empty_snap, &fallback)?,
        fallback
    );

    let mut snap = ExtensionConfigSnapshot::default();
    snap.revision = 2;
    snap.values
        .insert(CONFIG_KEY_MIRROR_MODE.to_owned(), serde_json::json!("cn"));
    snap.values.insert(
        CONFIG_KEY_SANDBOX_MODE.to_owned(),
        serde_json::json!("none"),
    );
    snap.values.insert(
        CONFIG_KEY_ALLOW_SKILL_WRITE.to_owned(),
        serde_json::json!(false),
    );
    snap.values.insert(
        CONFIG_KEY_DEFAULT_YIELD_MS.to_owned(),
        serde_json::json!(5000),
    );
    snap.values.insert(
        CONFIG_KEY_MAX_CONCURRENT_PROCS.to_owned(),
        serde_json::json!(8),
    );
    snap.values.insert(
        CONFIG_KEY_MAX_PROC_LIFETIME_SECS.to_owned(),
        serde_json::json!(0),
    );
    snap.values
        .insert(CONFIG_KEY_EXITED_TTL_SECS.to_owned(), serde_json::json!(0));

    let parsed = WorkspaceRuntimeConfig::from_snapshot(&snap, &fallback)?;
    assert_eq!(parsed.mirror_mode, MirrorMode::Cn);
    assert_eq!(parsed.sandbox_mode, SandboxMode::None);
    assert!(!parsed.allow_skill_write);
    assert_eq!(parsed.default_yield_ms, 5000);
    assert_eq!(parsed.max_concurrent_procs, 8);
    assert_eq!(parsed.max_proc_lifetime_secs, None);
    assert_eq!(parsed.exited_ttl_secs, None);

    let mut bad = ExtensionConfigSnapshot::default();
    bad.revision = 3;
    bad.values.insert(
        CONFIG_KEY_DEFAULT_YIELD_MS.to_owned(),
        serde_json::json!(10),
    );
    assert!(WorkspaceRuntimeConfig::from_snapshot(&bad, &fallback).is_err());
    Ok(())
}

#[test]
fn spool_readonly_logs_preserve_bot_cursor_and_fallback_to_disk() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let log_path = tmp.path().join("p1.log");
    // Tiny 4 KiB RAM ring so earlier lines spill strictly to disk while later lines remain in RAM.
    let spool = OutputSpool::new(SpoolConfig {
        ram_ring_bytes: 4 * 1024,
        head_preview_bytes: 1024,
        spool_path: Some(log_path.clone()),
        max_spool_file_bytes: 1024 * 1024,
    });

    let mut full = Vec::new();
    for i in 0..200 {
        let line = format!("line-{i:04}-中文输出-abcdefghijklmnopqrstuvwxyz\n");
        let cleaned = spool.push_folded(line.as_bytes());
        full.extend_from_slice(&cleaned);
    }
    std::fs::write(&log_path, &full)?;

    // Read tail and offset=0 via non-destructive operator APIs.
    let tail = spool.read_tail_readonly(512);
    assert!(tail.text.contains("line-0199-中文输出"));
    assert_eq!(tail.next_offset, u64::try_from(full.len())?);
    assert!(!tail.has_more);

    let from_start = spool.read_from_offset_readonly(0, 256);
    assert_eq!(from_start.start_offset, 0);
    assert!(from_start.text.starts_with("line-0000-中文输出"));
    assert!(from_start.has_more);
    assert_eq!(from_start.skipped_bytes, 0);

    // Crucial invariant: the Bot's own incremental cursor was never advanced by readonly calls.
    assert!(spool.has_unread());
    let bot_slice = spool.read_incremental(256);
    assert!(
        !bot_slice.text.is_empty(),
        "Bot incremental cursor must remain untouched by readonly log reads"
    );
    Ok(())
}

#[test]
fn workspace_dir_fs_list_and_read_enforce_confinement_and_binary_detection() -> TestResult {
    use om_ext_workspace::WorkspaceFsEntryKind;

    let tmp = tempfile::tempdir()?;
    let ws_root = tmp.path().join("ws");
    std::fs::create_dir_all(ws_root.join("src/nested"))?;
    std::fs::write(ws_root.join(".hidden"), "secret-dot")?;
    std::fs::write(ws_root.join("README.md"), "Hello 世界\nLine 2\n")?;
    std::fs::write(ws_root.join("src/main.rs"), "fn main() {}\n")?;
    std::fs::write(ws_root.join("src/nested/deep.txt"), "deep")?;
    // Valid PNG magic header + NUL bytes.
    std::fs::write(
        ws_root.join("chart.png"),
        [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x01],
    )?;

    #[cfg(unix)]
    {
        let outside = tmp.path().join("outside.txt");
        std::fs::write(&outside, "outside-secret")?;
        std::os::unix::fs::symlink(&outside, ws_root.join("escape_link"))?;
    }

    let dir = WorkspaceDir::open(&ws_root)?;

    // Non-recursive default excludes hidden files and lists dirs before files.
    let (listed_path, entries, truncated) = dir.list_entries(None, false, None, false, None)?;
    assert_eq!(listed_path, ".");
    assert!(!truncated);
    assert_eq!(entries[0].kind, WorkspaceFsEntryKind::Dir);
    assert_eq!(entries[0].path, "src");
    assert!(!entries.iter().any(|e| e.name == ".hidden"));
    #[cfg(unix)]
    assert!(
        entries
            .iter()
            .any(|e| e.name == "escape_link" && e.kind == WorkspaceFsEntryKind::Symlink)
    );

    // Recursive with include_hidden sees nested files and dotfile.
    let (_, rec_entries, _) = dir.list_entries(None, true, Some(3), true, Some(50))?;
    assert!(rec_entries.iter().any(|e| e.path == ".hidden"));
    assert!(rec_entries.iter().any(|e| e.path == "src/nested/deep.txt"));

    // Text slice pagination respects UTF-8 boundaries cleanly.
    let page1 = dir.read_file_slice("README.md", 0, 8)?;
    assert!(!page1.is_binary);
    assert!(page1.truncated);
    let content1 = page1.content.as_deref().unwrap_or("");
    assert_eq!(content1, "Hello ");
    let page2 = dir.read_file_slice("README.md", u64::try_from(page1.bytes_read)?, 64)?;
    assert!(!page2.truncated);
    assert_eq!(page2.content.as_deref(), Some("世界\nLine 2\n"));

    // Binary file returns is_binary = true and omits content.
    let bin = dir.read_file_slice("chart.png", 0, 64)?;
    assert!(bin.is_binary);
    assert!(bin.content.is_none());
    assert_eq!(bin.mime, "image/png");

    // Path traversal is strictly rejected.
    assert!(
        dir.list_entries(Some("../"), false, None, false, None)
            .is_err()
    );
    assert!(dir.read_file_slice("../outside.txt", 0, 64).is_err());
    #[cfg(unix)]
    assert!(dir.read_file_slice("escape_link", 0, 64).is_err());
    Ok(())
}

#[test]
fn workspace_manager_validates_control_namespace_and_supports_capability_only_mode() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws)?;

    let make_cfg = |ns: Option<&str>| -> Result<WorkspaceConfig, WorkspaceError> {
        Ok(WorkspaceConfig {
            mounts: vec![WorkspaceMount::new("ws", &ws, None)?],
            spool_dir: tmp.path().join("spools"),
            skills_dir: None,
            omachine: None,
            allow_skill_write: false,
            child_env: BTreeMap::new(),
            mirror_profile: MirrorProfile::Global,
            sandbox_mode: SandboxMode::None,
            self_exe: None,
            reap_on_bot_close: true,
            control_namespace: ns.map(str::to_owned),
            limits: WorkspaceLimits::default(),
        })
    };

    let custom = WorkspaceManager::new(make_cfg(Some("workspace-macbook"))?)?;
    assert_eq!(custom.control_namespace(), Some("workspace-macbook"));
    let specs = custom.control_services();
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].namespace, "workspace-macbook");

    let cap_only = WorkspaceManager::new(make_cfg(None)?)?;
    assert_eq!(cap_only.control_namespace(), None);
    assert_eq!(cap_only.control_services(), []);

    for bad in ["", "status", "BadNS", "ws_under"] {
        assert!(
            WorkspaceManager::new(make_cfg(Some(bad))?).is_err(),
            "invalid control namespace '{bad}' must be rejected"
        );
    }
    Ok(())
}

#[cfg(feature = "client")]
#[test]
fn workspace_cli_renders_proc_detail_and_input_views() {
    use host::theme::ColorMode;
    use om_ext_workspace::cli::ui::{render_workspace_proc_detail, render_workspace_proc_input};
    use om_ext_workspace::{
        ProcessState, ProcessSummary, WorkspaceProcDetail, WorkspaceProcInputResponse,
    };
    use proto::Actor;

    let summary = ProcessSummary {
        group: "ws".to_owned(),
        proc_id: "p7".to_owned(),
        owner: Actor::Foreground,
        pid: Some(4242),
        command: "cargo test".to_owned(),
        cwd: ".".to_owned(),
        state: ProcessState::Running,
        exit_code: None,
        signal: None,
        oom_killed: false,
        elapsed_ms: 1_500,
        silent_for_ms: 200,
        total_output_bytes: 2048,
        dropped_bytes: 0,
        stdin_open: true,
        spool_path: Some("/var/tmp/om-spool/ws/logs/p7.log".to_owned()),
    };
    let detail = WorkspaceProcDetail {
        summary: summary.clone(),
        full_command: "cargo test --workspace --all-features".to_owned(),
        started_at_ms: 1_700_000_000_000,
        finished_at_ms: None,
        tail_preview: "running 12 tests\ntest ok\n".to_owned(),
        tail_start_offset: 1024,
        tail_truncated_before: 1024,
    };
    let rendered_detail = render_workspace_proc_detail(&detail, ColorMode::Plain, Some(100));
    assert!(rendered_detail.contains("cargo test --workspace --all-features"));
    assert!(rendered_detail.contains("1.0 KiB earlier"));
    assert!(rendered_detail.contains("test ok"));

    let input_msg = render_workspace_proc_input(
        &WorkspaceProcInputResponse {
            proc: summary,
            bytes_written: 6,
            stdin_closed: true,
        },
        ColorMode::Plain,
    );
    assert!(input_msg.contains("6 B") && input_msg.contains("stdin closed"));
}

#[cfg(feature = "client")]
#[test]
fn workspace_cli_renders_fs_list_read_and_export_views() {
    use host::theme::ColorMode;
    use om_ext_workspace::cli::ui::{
        render_workspace_fs_export, render_workspace_fs_list, render_workspace_fs_read,
    };
    use om_ext_workspace::{
        WorkspaceFsEntry, WorkspaceFsEntryKind, WorkspaceFsExportBlobResponse,
        WorkspaceFsListResponse, WorkspaceFsReadResponse,
    };

    let ls_out = render_workspace_fs_list(
        &WorkspaceFsListResponse {
            group: "ws".to_owned(),
            path: ".".to_owned(),
            entries: vec![
                WorkspaceFsEntry {
                    path: "src".to_owned(),
                    name: "src".to_owned(),
                    kind: WorkspaceFsEntryKind::Dir,
                    size_bytes: 0,
                    modified_ms: None,
                    executable: false,
                },
                WorkspaceFsEntry {
                    path: "run.sh".to_owned(),
                    name: "run.sh".to_owned(),
                    kind: WorkspaceFsEntryKind::File,
                    size_bytes: 128,
                    modified_ms: None,
                    executable: true,
                },
            ],
            truncated: true,
        },
        ColorMode::Enabled,
        Some(80),
    );
    assert!(ls_out.contains("src/") && ls_out.contains("file*") && ls_out.contains("truncated"));

    let bin_read = render_workspace_fs_read(
        &WorkspaceFsReadResponse {
            group: "ws".to_owned(),
            path: "plot.png".to_owned(),
            mime: "image/png".to_owned(),
            size_bytes: 4096,
            offset_bytes: 0,
            bytes_read: 0,
            is_binary: true,
            truncated: false,
            content: None,
        },
        ColorMode::Plain,
    );
    assert!(bin_read.contains("Binary file detected") && bin_read.contains("om workspace export"));

    let exp = render_workspace_fs_export(
        &WorkspaceFsExportBlobResponse {
            group: "ws".to_owned(),
            blob_id: "sha256:abcd".to_owned(),
            path: "plot.png".to_owned(),
            mime: "image/png".to_owned(),
            name: Some("plot.png".to_owned()),
            size_bytes: 4096,
        },
        Some("/tmp/plot.png"),
        ColorMode::Plain,
    );
    assert!(exp.contains("sha256:abcd") && exp.contains("/tmp/plot.png"));
}

#[cfg(feature = "client")]
#[test]
fn workspace_control_client_validates_namespace() -> TestResult {
    use om_ext_workspace::WorkspaceControlClient;
    use sdk::{ClientConfig, OMachineClient};

    let client = OMachineClient::new(ClientConfig::new("http://127.0.0.1:18789", "tok_test"))?;
    let default_handle = WorkspaceControlClient::default_namespace(&client);
    assert_eq!(
        default_handle.namespace(),
        DEFAULT_WORKSPACE_CONTROL_NAMESPACE
    );

    let mac_handle = WorkspaceControlClient::new(&client, "workspace-macbook")?;
    assert_eq!(mac_handle.namespace(), "workspace-macbook");

    for bad in ["", "control", "Bad_NS"] {
        assert!(
            WorkspaceControlClient::new(&client, bad).is_err(),
            "WorkspaceControlClient must reject invalid namespace '{bad}'"
        );
    }
    Ok(())
}

#[test]
fn workspace_capability_groups_link_cleanly_across_multi_instance_sources() -> TestResult {
    use om_ext_workspace::{
        TOOL_DELETE_SKILL, TOOL_EXEC, TOOL_INSTALL_SKILL, TOOL_PROC, TOOL_PULL_BLOB, TOOL_PUSH_BLOB,
    };
    use proto::SourceId;
    use proto::capability::{
        encode_remote_capability_name, link_capability_template, link_schema_descriptions,
        namespace_remote_group,
    };

    let tmp = tempfile::tempdir()?;
    let ws = tmp.path().join("demo");
    std::fs::create_dir_all(&ws)?;
    let manager = WorkspaceManager::new(WorkspaceConfig {
        mounts: vec![WorkspaceMount::new("ws", &ws, None)?],
        spool_dir: tmp.path().join("spools"),
        skills_dir: None,
        omachine: None,
        allow_skill_write: true,
        child_env: BTreeMap::new(),
        mirror_profile: MirrorProfile::Global,
        sandbox_mode: SandboxMode::None,
        self_exe: None,
        reap_on_bot_close: true,
        control_namespace: Some(DEFAULT_WORKSPACE_CONTROL_NAMESPACE.to_owned()),
        limits: WorkspaceLimits::default(),
    })?;

    for raw_source in ["ext:workspace", "node:macbook"] {
        let source_id = SourceId::new(raw_source)?;
        for group in manager.capability_groups() {
            let namespaced = namespace_remote_group(&source_id, &group.name);
            let raw_names: Vec<&str> = group.entries.iter().map(|e| e.name.as_str()).collect();

            let claim = group.claim.as_deref().ok_or("missing claim")?;
            let linked_claim = link_capability_template(claim, &namespaced, &raw_names);
            assert_eq!(linked_claim.unresolved, Vec::<String>::new());
            assert!(linked_claim.text.contains(&namespaced));

            let inst = group
                .instructions
                .as_deref()
                .ok_or("missing instructions")?;
            let linked_inst = link_capability_template(inst, &namespaced, &raw_names);
            assert!(
                linked_inst.unresolved.is_empty(),
                "workspace instructions unresolved: {:?}",
                linked_inst.unresolved
            );
            for tool in [
                TOOL_EXEC,
                TOOL_PROC,
                TOOL_PULL_BLOB,
                TOOL_PUSH_BLOB,
                TOOL_INSTALL_SKILL,
                TOOL_DELETE_SKILL,
            ] {
                let expected = encode_remote_capability_name(&source_id, "ws", tool);
                assert!(
                    linked_inst.text.contains(&expected),
                    "expected '{expected}' in linked instructions: {}",
                    linked_inst.text
                );
            }

            assert!(
                !linked_inst.text.contains("oom_score_adj")
                    && !linked_inst.text.contains("cap-std")
                    && !linked_inst.text.contains("OMS"),
                "workspace instructions leaked internal jargon: {}",
                linked_inst.text
            );
            let proc_wire = encode_remote_capability_name(&source_id, "ws", TOOL_PROC);
            for entry in &group.entries {
                let desc = link_capability_template(&entry.description, &namespaced, &raw_names);
                assert_eq!(desc.unresolved, Vec::<String>::new());
                assert!(!desc.text.contains("Part::Blob") && !desc.text.contains("OMS"));
                let mut schema = entry.params_schema.clone();
                let schema_unresolved =
                    link_schema_descriptions(&mut schema, &namespaced, &raw_names);
                assert_eq!(schema_unresolved, Vec::<String>::new());
                if entry.name == TOOL_EXEC {
                    assert!(desc.text.contains(&proc_wire));
                    assert!(
                        schema["properties"]["interactive"]["description"]
                            .as_str()
                            .is_some_and(|s| s.contains(&proc_wire))
                    );
                }
            }
        }
    }
    Ok(())
}
