// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Focused unit tests for `om-ext-workspace` foundational layers:
//! workspace ID & persisted-state contracts, multi-directory `WorkspaceDirs` confinement (`cap-std`),
//! O(1)-RAM `OutputSpool` + per-stream `CrFolder`, interactive prompt idle-flushing, limits,
//! environment sanitization, Linux Landlock multi-dir plan, `<workspace_context>` `BeforeInfer`
//! XML escaping/clamping/routing, Agent-Native 7-law static checks, `om-call` bridge/CLI unit tests, and `om-workspace` CLI views.

mod call_bridge;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use om_ext_workspace::env::{
    build_sanitized_child_env, resolve_darwin_tmpdir_fallback_from,
    resolve_default_skills_dir_from, resolve_default_spool_dir_from, resolve_host_home_from,
};
use om_ext_workspace::path::sanitize_relative_path;
use om_ext_workspace::platform::{
    LaunchSpec, MacosRwEntry, active_shell, build_linux_sandbox_plan, build_macos_sandbox_plan,
    collect_protected_deny_ancestors, compile_macos_seatbelt_profile, parse_cgroup_oom_kill_count,
};
use om_ext_workspace::{
    CrFolder, DEFAULT_WORKSPACE_CONTROL_NAMESPACE, DEFAULT_WORKSPACE_GROUP, DEFAULT_WORKSPACE_ID,
    LABEL_WORKSPACE_ID, LABEL_WORKSPACE_NODE, MAX_BEFORE_INFER_FG_BYTES, MAX_WAIT_MS, MAX_YIELD_MS,
    MirrorProfile, OutputSpool, PersistedWorkspacesState, SandboxMode, SpoolConfig,
    TOOL_DELETE_SKILL, TOOL_EXEC, TOOL_INSTALL_SKILL, TOOL_PROC, TOOL_PULL_BLOB, TOOL_PUSH_BLOB,
    WORKSPACES_STATE_SCHEMA_VERSION, WorkspaceConfig, WorkspaceDir, WorkspaceDirs, WorkspaceError,
    WorkspaceLimits, WorkspaceManager, WorkspaceRecord, WorkspaceUpsertRequest,
    apply_mirror_defaults, detect_mime, is_valid_workspace_id, probe_workspace,
    select_mirror_profile,
};
use proto::capability::AgentExposure;
use proto::hook::HookPoint;
use proto::{Actor, BotId, SourceId, UpcallKind};
use tokio::io::AsyncWriteExt as _;

type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

fn test_source_id() -> Result<SourceId, Box<dyn std::error::Error>> {
    Ok(SourceId::new("ext:workspace")?)
}

fn make_unit_config(
    workdir: PathBuf,
    spool_dir: PathBuf,
    child_env: BTreeMap<String, String>,
) -> Result<WorkspaceConfig, Box<dyn std::error::Error>> {
    Ok(WorkspaceConfig {
        source_id: test_source_id()?,
        default_workdir: workdir,
        custom_claim: None,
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
    })
}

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
fn workspace_id_validation_and_persisted_state_roundtrip() -> TestResult {
    for valid in [
        DEFAULT_WORKSPACE_ID,
        "a",
        "0",
        "o-machine",
        "proj.v2_test",
        "a-b-c",
    ] {
        assert!(
            is_valid_workspace_id(valid),
            "expected '{valid}' to be a valid workspace_id"
        );
    }
    let too_long = "a".repeat(65);
    for invalid in [
        "",
        ".hidden",
        "trailing.",
        "-leading",
        "trailing-",
        "a..b",
        "ProjA",
        "a/b",
        "a\\b",
        "has space",
        too_long.as_str(),
    ] {
        assert!(
            !is_valid_workspace_id(invalid),
            "expected '{invalid}' to be rejected"
        );
    }

    let state = PersistedWorkspacesState {
        schema_version: WORKSPACES_STATE_SCHEMA_VERSION,
        workspaces: vec![WorkspaceRecord {
            workspace_id: "proj-a".to_owned(),
            name: Some("Project A".to_owned()),
            root: PathBuf::from("/workspace/proj-a"),
            extra_dirs: vec![PathBuf::from("/workspace/shared")],
            created_at_ms: 1_700_000_000_000,
            updated_at_ms: 1_700_000_123_000,
        }],
    };
    let encoded = serde_json::to_value(&state)?;
    let decoded: PersistedWorkspacesState = serde_json::from_value(encoded)?;
    assert_eq!(decoded, state);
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
fn workspace_dir_atomic_write_read_open_existing_and_symlink_confinement() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let missing_dir = tmp.path().join("does-not-exist");
    assert!(matches!(
        WorkspaceDir::open_existing(&missing_dir),
        Err(WorkspaceError::NotFound(_))
    ));
    assert!(
        !missing_dir.exists(),
        "open_existing must never create missing directories"
    );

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
fn workspace_dirs_multi_dir_confinement_longest_prefix_and_symlink_safety() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("proj");
    let extra = tmp.path().join("shared");
    let extra_evil = tmp.path().join("shared-evil");
    let nested_extra = root.join("vendor");
    std::fs::create_dir_all(root.join("src"))?;
    std::fs::create_dir_all(&extra)?;
    std::fs::create_dir_all(&extra_evil)?;
    std::fs::create_dir_all(&nested_extra)?;
    std::fs::write(root.join("src/main.rs"), "fn main() {}\n")?;
    std::fs::write(extra.join("notes.txt"), "shared notes\n")?;
    std::fs::write(extra_evil.join("secret.txt"), "must not read\n")?;
    std::fs::write(nested_extra.join("dep.txt"), "vendor dep\n")?;

    // Missing dir fails when create_if_missing == false without creating anything.
    let missing_extra = tmp.path().join("missing-extra");
    assert!(WorkspaceDirs::open_existing(&root, std::slice::from_ref(&missing_extra)).is_err());
    assert!(!missing_extra.exists());

    // Duplicate extra_dirs and root-duplicate are silently deduplicated.
    let dirs = WorkspaceDirs::open(
        &root,
        &[
            root.clone(),
            extra.clone(),
            extra.clone(),
            nested_extra.clone(),
        ],
        false,
    )?;
    assert_eq!(dirs.extra_canonical_roots().len(), 2);

    // 1. Relative path resolves against primary root.
    let (rel_display, rel_bytes) = dirs.read_regular_file("src/main.rs", 0)?;
    assert_eq!(rel_display, "src/main.rs");
    assert_eq!(rel_bytes, b"fn main() {}\n");

    // 2. Absolute path inside primary root resolves cleanly to relative display path.
    let abs_root_file = dirs.canonical_root().join("src/main.rs");
    let (abs_root_display, abs_root_bytes) =
        dirs.read_regular_file(&abs_root_file.display().to_string(), 0)?;
    assert_eq!(abs_root_display, "src/main.rs");
    assert_eq!(abs_root_bytes, b"fn main() {}\n");

    // 3. Absolute path inside extra_dir works for read, write, list, read_file_slice, and cwd.
    let extra_canon = extra.canonicalize()?;
    let extra_note_str = extra.join("notes.txt").display().to_string();
    let (extra_display, extra_bytes) = dirs.read_regular_file(&extra_note_str, 0)?;
    assert_eq!(
        extra_display,
        format!("{}/notes.txt", extra_canon.display())
    );
    assert_eq!(extra_bytes, b"shared notes\n");

    let new_extra_target = extra.join("sub/created.txt").display().to_string();
    let written_display = dirs.write_file_atomic(&new_extra_target, b"hello-extra", false)?;
    assert_eq!(
        written_display,
        format!("{}/sub/created.txt", extra_canon.display())
    );
    let slice = dirs.read_file_slice(&written_display, 0, 64)?;
    assert_eq!(slice.content.as_deref(), Some("hello-extra"));

    let (listed_dir, entries, _) = dirs.list_entries(
        Some(&extra.display().to_string()),
        true,
        Some(3),
        false,
        None,
    )?;
    assert_eq!(listed_dir, extra_canon.display().to_string());
    assert!(
        entries
            .iter()
            .any(|e| e.path == format!("{}/sub/created.txt", extra_canon.display())),
        "entries in extra_dir should carry absolute composable paths: {entries:?}"
    );

    let (resolved_cwd, cwd_display) = dirs.resolve_cwd(Some(&extra.display().to_string()))?;
    assert_eq!(resolved_cwd, extra_canon);
    assert_eq!(cwd_display, extra_canon.display().to_string());

    // 4. Longest-prefix match: nested_extra wins over root for paths under root/vendor.
    let vendor_file = nested_extra.canonicalize()?.join("dep.txt");
    let (vendor_display, vendor_bytes) =
        dirs.read_regular_file(&vendor_file.display().to_string(), 0)?;
    assert_eq!(vendor_display, vendor_file.display().to_string());
    assert_eq!(vendor_bytes, b"vendor dep\n");

    // 5. Security rejections: false sibling prefix, `..` inside absolute path, external path, symlink escape.
    assert!(matches!(
        dirs.read_regular_file(&extra_evil.join("secret.txt").display().to_string(), 0),
        Err(WorkspaceError::PathViolation(_))
    ));
    let traversal_abs = format!("{}/../shared-evil/secret.txt", extra_canon.display());
    assert!(matches!(
        dirs.read_regular_file(&traversal_abs, 0),
        Err(WorkspaceError::PathViolation(_))
    ));
    assert!(matches!(
        dirs.validate_path_before_transfer("/etc/passwd"),
        Err(WorkspaceError::PathViolation(_))
    ));

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            extra_evil.join("secret.txt"),
            extra.join("symlink_escape.txt"),
        )?;
        assert!(
            dirs.read_regular_file(&extra.join("symlink_escape.txt").display().to_string(), 0)
                .is_err()
        );
    }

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
#[allow(clippy::too_many_lines)]
fn linux_sandbox_plan_includes_extra_dirs_rw_and_keeps_logs_skills_ro() {
    let spec = LaunchSpec {
        command: "python3 app.py".to_owned(),
        cwd: Path::new("/workspace/proj-a/sub").to_path_buf(),
        workspace_root: Path::new("/workspace/proj-a").to_path_buf(),
        extra_dirs: vec![
            Path::new("/workspace/shared-docs").to_path_buf(),
            Path::new("/workspace/datasets").to_path_buf(),
            Path::new("/workspace/shared-docs").to_path_buf(),
        ],
        home_dir: Path::new("/var/tmp/om-spool/proj-a/home").to_path_buf(),
        temp_dir: Path::new("/var/tmp/om-spool/proj-a/tmp/p1").to_path_buf(),
        spool_logs_dir: Some(Path::new("/var/tmp/om-spool/proj-a/logs").to_path_buf()),
        skills_dir: Some(Path::new("/var/lib/om-skills").to_path_buf()),
        env: BTreeMap::new(),
        pipe_stdin: false,
        sandbox_mode: SandboxMode::Auto,
        self_exe: None,
        host_home: None,
        darwin_temp_dirs: Vec::new(),
        call_bin_dir: None,
        call_bin_target_dir: None,
    };
    let plan = build_linux_sandbox_plan(&spec);
    assert!(plan.enable_landlock);
    assert!(!plan.strict_landlock);
    assert!(plan.raise_oom_score_adj);
    assert!(
        plan.read_write_paths
            .contains(&Path::new("/workspace/proj-a").to_path_buf())
    );
    assert!(
        plan.read_write_paths
            .contains(&Path::new("/workspace/shared-docs").to_path_buf()),
        "extra_dirs must be granted RW in Linux Landlock plan"
    );
    assert!(
        plan.read_write_paths
            .contains(&Path::new("/workspace/datasets").to_path_buf()),
        "all extra_dirs must be granted RW in Linux Landlock plan"
    );
    assert_eq!(
        plan.read_write_paths
            .iter()
            .filter(|p| p.as_path() == Path::new("/workspace/shared-docs"))
            .count(),
        1,
        "duplicate extra_dirs must be deduplicated in Landlock plan"
    );
    assert!(
        plan.read_write_paths
            .contains(&Path::new("/var/tmp/om-spool/proj-a/home").to_path_buf())
    );
    assert!(
        plan.read_write_paths
            .contains(&Path::new("/var/tmp/om-spool/proj-a/tmp/p1").to_path_buf())
    );
    assert!(
        plan.read_only_paths
            .contains(&Path::new("/var/tmp/om-spool/proj-a/logs").to_path_buf())
    );
    assert!(
        !plan
            .read_write_paths
            .contains(&Path::new("/var/tmp/om-spool/proj-a/logs").to_path_buf())
    );
    assert!(
        !plan
            .read_write_paths
            .contains(&Path::new("/var/lib/om-skills").to_path_buf())
    );
    assert!(
        plan.read_only_paths
            .contains(&Path::new("/var/lib/om-skills").to_path_buf())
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
        extra_dirs: Vec::new(),
        home_dir: Path::new("/var/tmp/om-spool/default/home").to_path_buf(),
        temp_dir: Path::new("/var/tmp/om-spool/default/tmp/p2").to_path_buf(),
        spool_logs_dir: None,
        skills_dir: None,
        env: BTreeMap::new(),
        pipe_stdin: false,
        sandbox_mode: SandboxMode::None,
        self_exe: None,
        host_home: None,
        darwin_temp_dirs: Vec::new(),
        call_bin_dir: None,
        call_bin_target_dir: None,
    });
    assert!(!disabled.enable_landlock);
    assert!(disabled.raise_oom_score_adj);

    let cgroup_sample = "low 0\nhigh 12\nmax 3\noom 1\noom_kill 2\noom_group_kill 0\n";
    assert_eq!(parse_cgroup_oom_kill_count(cgroup_sample), Some(2));
    assert_eq!(parse_cgroup_oom_kill_count("low 0\nhigh 0\n"), None);
}

#[test]
fn macos_sandbox_plan_enforces_strict_write_allowlist_and_shadow_guarded_redlines() {
    let host_home = Path::new("/Users/tester").to_path_buf();
    let darwin_t = Path::new("/var/folders/ab/cd123/T").to_path_buf();
    let darwin_c = Path::new("/var/folders/ab/cd123/C").to_path_buf();
    let spec = LaunchSpec {
        command: "cargo test".to_owned(),
        cwd: Path::new("/Users/tester/.o-machine-server/workspaces/default").to_path_buf(),
        workspace_root: Path::new("/Users/tester/.o-machine-server/workspaces/default")
            .to_path_buf(),
        extra_dirs: vec![
            Path::new("/Users/tester/code/shared-lib").to_path_buf(),
            Path::new("/Users/tester/code/shared-lib").to_path_buf(),
        ],
        home_dir: Path::new("/Users/tester/.cache/om-ext-workspace/spools/default/home")
            .to_path_buf(),
        temp_dir: Path::new("/Users/tester/.cache/om-ext-workspace/spools/default/tmp/p1")
            .to_path_buf(),
        spool_logs_dir: Some(
            Path::new("/Users/tester/.cache/om-ext-workspace/spools/default/logs").to_path_buf(),
        ),
        skills_dir: Some(Path::new("/Users/tester/.cache/om-ext-workspace/skills").to_path_buf()),
        env: BTreeMap::new(),
        pipe_stdin: false,
        sandbox_mode: SandboxMode::Strict,
        self_exe: None,
        host_home: Some(host_home.clone()),
        darwin_temp_dirs: vec![darwin_t.clone(), darwin_c.clone(), darwin_t.clone()],
        call_bin_dir: None,
        call_bin_target_dir: None,
    };

    let plan = build_macos_sandbox_plan(&spec);
    assert!(plan.enable_seatbelt);
    assert!(plan.strict_seatbelt);
    assert!(plan.read_write_paths.contains(&spec.workspace_root));
    assert!(
        plan.read_write_paths
            .contains(&Path::new("/Users/tester/code/shared-lib").to_path_buf())
    );
    assert_eq!(
        plan.read_write_paths
            .iter()
            .filter(|p| p.as_path() == Path::new("/Users/tester/code/shared-lib"))
            .count(),
        1,
        "duplicate extra_dirs must be deduplicated in macOS plan"
    );
    assert!(plan.read_write_paths.contains(&spec.home_dir));
    assert!(plan.read_write_paths.contains(&spec.temp_dir));
    assert!(plan.read_write_paths.contains(&darwin_t));
    assert!(plan.read_write_paths.contains(&darwin_c));
    assert!(
        plan.read_write_paths
            .contains(&Path::new("/dev/null").to_path_buf())
    );
    assert!(
        !plan
            .read_write_paths
            .contains(&Path::new("/private/var/folders").to_path_buf()),
        "must not grant blanket /private/var/folders write access"
    );
    assert!(
        !plan
            .read_write_paths
            .contains(&Path::new("/Users/tester/.cache/om-ext-workspace/skills").to_path_buf()),
        "skills_dir must remain read-only (outside write allowlist)"
    );
    assert!(
        !plan.read_write_paths.contains(
            &Path::new("/Users/tester/.cache/om-ext-workspace/spools/default/logs").to_path_buf()
        ),
        "spool_logs_dir must remain read-only (outside write allowlist)"
    );

    // Red-line sensitive paths must be blocked, while supervised workspace under
    // `~/.o-machine-server/workspaces/default` is NOT shadowed.
    for expected_deny in [
        Path::new("/Library/Keychains").to_path_buf(),
        host_home.join(".ssh"),
        host_home.join(".aws"),
        host_home.join("Library/Keychains"),
        host_home.join(".o-machine/tokens"),
        host_home.join(".o-machine-server/secrets"),
        host_home.join(".o-machine-server/identity"),
    ] {
        assert!(
            plan.deny_paths.contains(&expected_deny),
            "expected red-line deny path '{}' missing",
            expected_deny.display()
        );
    }
    assert!(
        !plan
            .deny_paths
            .iter()
            .any(|deny| spec.workspace_root.starts_with(deny)),
        "supervised workspace root must never be shadowed by any deny rule"
    );

    assert_macos_shadow_guard_edge_cases(&spec, &host_home);
}

fn assert_macos_shadow_guard_edge_cases(base: &LaunchSpec, host_home: &Path) {
    // Shadow-Guard skips denying an explicitly mounted directory (e.g. `~/.aws/proj`)
    // while keeping unrelated red-line paths (`~/.ssh`) blocked.
    let explicit_aws = build_macos_sandbox_plan(&LaunchSpec {
        cwd: host_home.join(".aws/proj"),
        workspace_root: host_home.join(".aws/proj"),
        ..base.clone()
    });
    assert!(!explicit_aws.deny_paths.contains(&host_home.join(".aws")));
    assert!(explicit_aws.deny_paths.contains(&host_home.join(".ssh")));

    // Mounting host_home itself must STILL deny nested red-line subdirs like `~/.ssh`.
    let mounted_home = build_macos_sandbox_plan(&LaunchSpec {
        cwd: host_home.to_path_buf(),
        workspace_root: host_home.to_path_buf(),
        ..base.clone()
    });
    assert!(mounted_home.deny_paths.contains(&host_home.join(".ssh")));

    let disabled = build_macos_sandbox_plan(&LaunchSpec {
        sandbox_mode: SandboxMode::None,
        ..base.clone()
    });
    assert!(!disabled.enable_seatbelt);
    assert!(!disabled.strict_seatbelt);
}

#[test]
fn compile_macos_seatbelt_profile_parameterizes_paths_and_blocks_keychains_and_moves() -> TestResult
{
    let tricky_dir = PathBuf::from("/Users/tester/proj \"a\" \\ (中文)");
    let dev_null = PathBuf::from("/dev/null");
    let host_home = PathBuf::from("/Users/tester");
    let deny_ssh = host_home.join(".ssh");
    let deny_keychains = host_home.join("Library/Keychains");

    let rw_entries = vec![
        MacosRwEntry {
            path: tricky_dir.clone(),
            is_dir: true,
        },
        MacosRwEntry {
            path: host_home.clone(),
            is_dir: true,
        },
        MacosRwEntry {
            path: dev_null.clone(),
            is_dir: false,
        },
    ];
    let denies = vec![deny_ssh.clone(), deny_keychains.clone()];
    let ancestors = collect_protected_deny_ancestors(&denies, &[tricky_dir.clone(), host_home]);
    assert!(
        ancestors.contains(&PathBuf::from("/Users/tester/Library")),
        "ancestor inside mounted home must be move-protected: {ancestors:?}"
    );
    assert!(
        ancestors.contains(&PathBuf::from("/Users/tester")),
        "mounted home itself must be move-protected when containing denied subdirs"
    );
    assert!(
        !ancestors.contains(&PathBuf::from("/")),
        "filesystem root must never be emitted as an unlink target"
    );

    let inv = compile_macos_seatbelt_profile(&rw_entries, &denies, &ancestors)?;

    // Tricky path must ONLY live in `-D` params, NEVER raw-interpolated into SBPL policy text.
    assert!(
        !inv.policy.contains("中文") && !inv.policy.contains("proj"),
        "policy must bind dynamic paths strictly via (param ...): {}",
        inv.policy
    );
    assert!(
        inv.params
            .iter()
            .any(|(k, v)| k == "RW_0" && v == "/Users/tester/proj \"a\" \\ (中文)")
    );
    assert!(
        inv.policy
            .contains("(allow file-write* (subpath (param \"RW_0\")))")
    );
    assert!(
        inv.policy
            .contains("(allow file-write* (literal (param \"RW_2\")))")
    );

    // All 5 macOS Keychain Mach IPC daemons + Python IPC + JVM sysctl + signal isolation.
    for required in [
        "(deny default)",
        "(allow file-read*)",
        "(allow process-exec*)",
        "(allow file-map-executable)",
        "(allow signal (target self))",
        "(allow signal (target same-sandbox))",
        "(allow ipc-posix-sem*)",
        "(allow sysctl-write (sysctl-name \"kern.grade_cputype\"))",
        "(deny mach-lookup (global-name \"com.apple.SecurityServer\"))",
        "(deny mach-lookup (global-name \"com.apple.securityd\"))",
        "(deny mach-lookup (global-name \"com.apple.security.keychaind\"))",
        "(deny mach-lookup (global-name \"com.apple.secd\"))",
        "(deny mach-lookup (global-name \"com.apple.security.agent\"))",
        "(deny file-read-data (subpath (param \"DENY_0\")))",
        "(deny file-write-unlink (require-all (vnode-type DIRECTORY) (literal (param \"DENY_ANC_0\"))))",
    ] {
        assert!(
            inv.policy.contains(required),
            "missing expected SBPL rule '{required}'"
        );
    }

    // Network socket deny must appear AFTER `(allow network*)` for Seatbelt last-match-wins.
    let net_allow_pos = inv
        .policy
        .find("(allow network*)")
        .ok_or("missing (allow network*)")?;
    let net_deny_pos = inv
        .policy
        .find("(deny network-outbound (subpath (param \"DENY_0\")))")
        .ok_or("missing network-outbound deny")?;
    assert!(net_deny_pos > net_allow_pos);

    // NUL bytes and empty paths must be rejected cleanly.
    assert!(compile_macos_seatbelt_profile(&[], &[PathBuf::from("/tmp/bad\0path")], &[]).is_err());
    assert!(compile_macos_seatbelt_profile(&[], &[PathBuf::new()], &[]).is_err());

    // Normal project workspace (outside host_home) produces zero ancestor move-guards.
    let isolated_ancestors =
        collect_protected_deny_ancestors(&denies, &[PathBuf::from("/Users/tester/code/app")]);
    assert_eq!(isolated_ancestors, Vec::<PathBuf>::new());
    Ok(())
}

#[test]
fn env_host_home_and_darwin_tmpdir_resolvers_enforce_boundaries() {
    assert_eq!(
        resolve_host_home_from(|k| (k == "HOME").then(|| " /Users/alice ".to_owned())),
        Some(PathBuf::from("/Users/alice"))
    );
    assert_eq!(
        resolve_host_home_from(|k| (k == "HOME").then(|| "   ".to_owned())),
        None
    );
    assert_eq!(
        resolve_darwin_tmpdir_fallback_from(|k| {
            (k == "TMPDIR").then(|| "/var/folders/mf/abc/T/".to_owned())
        }),
        Some(PathBuf::from("/var/folders/mf/abc/T/"))
    );
    assert_eq!(
        resolve_darwin_tmpdir_fallback_from(|k| {
            (k == "TMPDIR").then(|| "/private/var/folders/mf/abc/T".to_owned())
        }),
        Some(PathBuf::from("/private/var/folders/mf/abc/T"))
    );
    assert_eq!(
        resolve_darwin_tmpdir_fallback_from(|k| (k == "TMPDIR").then(|| "/tmp".to_owned())),
        None
    );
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
    assert_eq!(
        select_mirror_profile(
            Some(Duration::from_millis(80)),
            Some(Duration::from_millis(20))
        ),
        MirrorProfile::Global
    );
    assert_eq!(
        select_mirror_profile(None, Some(Duration::from_millis(45))),
        MirrorProfile::Cn
    );
    assert_eq!(
        select_mirror_profile(
            Some(Duration::from_millis(1_200)),
            Some(Duration::from_millis(40))
        ),
        MirrorProfile::Cn
    );
    assert_eq!(
        select_mirror_profile(
            Some(Duration::from_millis(700)),
            Some(Duration::from_millis(300))
        ),
        MirrorProfile::Global
    );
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

    assert_eq!(
        cn_env.get("NPM_CONFIG_REGISTRY").map(String::as_str),
        Some("https://npm.corp.internal")
    );
    assert!(!cn_env.contains_key("UV_DEFAULT_INDEX"));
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

    let mut fresh_cn = BTreeMap::new();
    apply_mirror_defaults(&mut fresh_cn, MirrorProfile::Cn);
    assert_eq!(
        fresh_cn.get("UV_DEFAULT_INDEX").map(String::as_str),
        Some("https://mirrors.aliyun.com/pypi/simple/")
    );
}

#[test]
fn capability_groups_expose_single_static_ws_group_and_mirror_profile() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let ws = tmp.path().join("o-machine-demo");
    let spool_dir = tmp.path().join("spools");
    let fake_bin = tmp.path().join("bin");
    std::fs::create_dir_all(ws.join(".git"))?;
    std::fs::create_dir_all(&fake_bin)?;
    std::fs::write(ws.join("AGENTS.md"), "# Instructions\n")?;
    std::fs::write(ws.join("Cargo.toml"), "[workspace]\n")?;
    create_fake_tool(&fake_bin, "rg", true)?;

    let mut child_env = BTreeMap::new();
    child_env.insert("PATH".to_owned(), fake_bin.display().to_string());

    let manager = WorkspaceManager::new(make_unit_config(ws.clone(), spool_dir, child_env)?)?;
    assert_eq!(
        manager.workspace_status().mirror_profile,
        MirrorProfile::Global
    );

    let groups = manager.capability_groups();
    assert_eq!(groups.len(), 1);
    let group = &groups[0];
    assert_eq!(group.name, DEFAULT_WORKSPACE_GROUP);
    assert_eq!(group.exposure, AgentExposure::Bot);

    let claim = group.claim.as_deref().unwrap_or("");
    assert!(claim.len() <= 512, "claim must stay compact: {claim}");
    assert!(claim.contains("{{group}}"));

    let instructions = group.instructions.as_deref().unwrap_or("");
    assert!(instructions.contains(active_shell()));
    assert!(instructions.contains("Persistent `$HOME`"));
    assert!(instructions.contains("<workspace_context>"));
    assert!(
        !instructions.contains("o-machine-demo") && !instructions.contains("Cargo.toml"),
        "static node instructions must remain free of per-directory probe details: {instructions}"
    );
    assert!(!instructions.contains("Mainland China mirror profile"));
    assert!(group.entries.iter().any(|spec| spec.name == TOOL_EXEC));
    assert!(group.entries.iter().any(|spec| spec.name == TOOL_PROC));

    let mut cn_cfg = make_unit_config(
        tmp.path().join("cn-workspace"),
        tmp.path().join("cn-spools"),
        BTreeMap::new(),
    )?;
    cn_cfg.mirror_profile = MirrorProfile::Cn;
    let cn_mgr = WorkspaceManager::new(cn_cfg)?;
    assert_eq!(cn_mgr.workspace_status().mirror_profile, MirrorProfile::Cn);
    let cn_groups = cn_mgr.capability_groups();
    let cn_inst = cn_groups[0].instructions.as_deref().unwrap_or("");
    assert!(cn_inst.contains("Mainland China mirror profile active"));
    Ok(())
}

#[tokio::test]
async fn before_infer_workspace_context_escaping_clamping_sorting_and_3state_routing() -> TestResult
{
    let tmp = tempfile::tempdir()?;
    let default_dir = tmp.path().join("default-ws");
    let proj_old = tmp.path().join("proj-old");
    let proj_new = tmp.path().join("proj-new");
    let shared_extra = tmp.path().join("shared-extra");
    let fake_bin = tmp.path().join("bin");
    std::fs::create_dir_all(&default_dir)?;
    std::fs::create_dir_all(proj_old.join(".git"))?;
    std::fs::create_dir_all(proj_new.join(".git"))?;
    std::fs::create_dir_all(&shared_extra)?;
    std::fs::create_dir_all(&fake_bin)?;
    std::fs::write(proj_new.join("Cargo.toml"), "[package]\n")?;
    std::fs::write(proj_new.join("AGENTS.md"), "# Rules\n")?;
    create_fake_tool(&fake_bin, "rg", true)?;
    create_fake_tool(&fake_bin, "git", true)?;

    let mut child_env = BTreeMap::new();
    child_env.insert("PATH".to_owned(), fake_bin.display().to_string());
    let manager = WorkspaceManager::new(make_unit_config(
        default_dir.clone(),
        tmp.path().join("spools"),
        child_env,
    )?)?;

    manager
        .workspace_upsert(&WorkspaceUpsertRequest {
            workspace_id: "proj-old".to_owned(),
            name: Some("Older & <Project>".to_owned()),
            root: Some(proj_old),
            extra_dirs: Vec::new(),
            create_if_missing: false,
        })
        .await?;
    tokio::time::sleep(Duration::from_millis(10)).await;
    manager
        .workspace_upsert(&WorkspaceUpsertRequest {
            workspace_id: "proj-new".to_owned(),
            name: Some("Newer </workspace_context> \"App\"".to_owned()),
            root: Some(proj_new.clone()),
            extra_dirs: vec![shared_extra.clone()],
            create_if_missing: false,
        })
        .await?;

    assert_eq!(manager.capability_groups().len(), 1);
    assert_foreground_before_infer_xml(&manager)?;
    assert_bot_before_infer_routing(&manager, &default_dir, &proj_new, &shared_extra)?;
    Ok(())
}

fn assert_foreground_before_infer_xml(manager: &WorkspaceManager) -> TestResult {
    let empty_labels = BTreeMap::new();
    let fg_xml = manager
        .render_workspace_context(&Actor::Foreground, &empty_labels, 8192)
        .ok_or("expected Foreground workspace_context")?;
    assert!(fg_xml.len() <= MAX_BEFORE_INFER_FG_BYTES);
    assert!(
        fg_xml.starts_with("<workspace_context node=\"workspace\" group=\"ext_workspace_ws\">")
    );
    assert!(fg_xml.ends_with("</workspace_context>"));
    assert_eq!(
        fg_xml.matches("</workspace_context>").count(),
        1,
        "hostile closing tag inside workspace name must be XML-escaped: {fg_xml}"
    );
    assert!(fg_xml.contains("&lt;/workspace_context&gt;"));
    assert!(fg_xml.contains("Older &amp; &lt;Project&gt;"));
    assert!(fg_xml.contains("spawn") && fg_xml.contains("patch_bot"));
    assert!(fg_xml.contains(LABEL_WORKSPACE_NODE) && fg_xml.contains(LABEL_WORKSPACE_ID));
    assert!(
        fg_xml.contains("and groups [\"ext_workspace_ws\"]"),
        "Foreground workspace_context must reference exact spawn/patch_bot `groups` field: {fg_xml}"
    );
    assert!(
        !fg_xml.contains("and capabilities ["),
        "Foreground workspace_context must not advertise stale `capabilities` parameter name: {fg_xml}"
    );

    let pos_default = fg_xml.find("- default").ok_or("missing default")?;
    let pos_new = fg_xml.find("- proj-new").ok_or("missing proj-new")?;
    let pos_old = fg_xml.find("- proj-old").ok_or("missing proj-old")?;
    assert!(pos_default < pos_new && pos_new < pos_old);

    let tight_fg = manager
        .render_workspace_context(&Actor::Foreground, &empty_labels, 260)
        .ok_or("expected clamped Foreground workspace_context")?;
    assert!(tight_fg.len() <= 260);
    assert!(tight_fg.ends_with("</workspace_context>"));
    assert!(
        manager
            .render_workspace_context(&Actor::Foreground, &empty_labels, 16)
            .is_none()
    );
    Ok(())
}

fn assert_bot_before_infer_routing(
    manager: &WorkspaceManager,
    default_dir: &Path,
    proj_new: &Path,
    shared_extra: &Path,
) -> TestResult {
    let empty_labels = BTreeMap::new();
    let bot_actor = Actor::Bot {
        id: BotId::new("bot_test_1")?,
        name: "coder".to_owned(),
        role: None,
        hop: 0,
    };
    let mut bound_labels = BTreeMap::new();
    bound_labels.insert(LABEL_WORKSPACE_NODE.to_owned(), "workspace".to_owned());
    bound_labels.insert(LABEL_WORKSPACE_ID.to_owned(), "proj-new".to_owned());
    let bot_xml = manager
        .render_workspace_context(&bot_actor, &bound_labels, 4096)
        .ok_or("expected bound Bot workspace_context")?;
    assert!(bot_xml.contains(&format!("root: {}", proj_new.canonicalize()?.display())));
    assert!(bot_xml.contains(&format!(
        "extra_dirs: {}",
        shared_extra.canonicalize()?.display()
    )));
    assert!(bot_xml.contains("Cargo.toml"));
    assert!(bot_xml.contains("read AGENTS.md before modifying code"));
    assert!(bot_xml.contains("tools: rg, git"));
    assert!(bot_xml.ends_with("</workspace_context>"));

    let mut missing_labels = BTreeMap::new();
    missing_labels.insert(LABEL_WORKSPACE_NODE.to_owned(), "workspace".to_owned());
    missing_labels.insert(LABEL_WORKSPACE_ID.to_owned(), "gone-proj".to_owned());
    let missing_xml = manager
        .render_workspace_context(&bot_actor, &missing_labels, 4096)
        .ok_or("expected not_found Bot workspace_context")?;
    assert!(missing_xml.contains("status=\"not_found\""));
    assert!(missing_xml.contains("Do not retry"));

    let unbound_xml = manager
        .render_workspace_context(&bot_actor, &empty_labels, 4096)
        .ok_or("expected unbound Bot workspace_context")?;
    assert!(unbound_xml.contains("workspace_id=\"default\""));
    assert!(unbound_xml.contains(&format!(
        "default: {}",
        default_dir.canonicalize()?.display()
    )));
    assert!(unbound_xml.len() < 300);

    let mut other_node_labels = BTreeMap::new();
    other_node_labels.insert(LABEL_WORKSPACE_NODE.to_owned(), "other-macbook".to_owned());
    other_node_labels.insert(LABEL_WORKSPACE_ID.to_owned(), "proj-x".to_owned());
    assert!(
        manager
            .render_workspace_context(&bot_actor, &other_node_labels, 4096)
            .is_none()
    );

    let mut partial_labels = BTreeMap::new();
    partial_labels.insert(LABEL_WORKSPACE_ID.to_owned(), "proj-new".to_owned());
    let partial_xml = manager
        .render_workspace_context(&bot_actor, &partial_labels, 4096)
        .ok_or("expected partial-label Bot not_found workspace_context")?;
    assert!(partial_xml.contains("status=\"not_found\""));
    assert!(partial_xml.contains(LABEL_WORKSPACE_NODE));
    assert!(partial_xml.contains("Do not retry"));
    Ok(())
}

#[test]
fn workspace_manifest_declares_valid_permissions_hooks_signals_and_hot_config() -> TestResult {
    let manifest = host::extension::parse_extension_manifest(include_str!("../../extension.toml"))?;
    let ext_id = manifest.default_extension_id()?;
    assert_eq!(manifest.extension.package.as_str(), "omachine/workspace");
    assert_eq!(ext_id.as_str(), "workspace");
    let perms = manifest.bind_permissions(&ext_id)?;
    assert!(perms.upcalls.contains(&UpcallKind::Capability));
    assert!(perms.upcalls.contains(&UpcallKind::Hook));
    assert!(perms.upcalls.contains(&UpcallKind::Control));
    assert!(perms.upcalls.contains(&UpcallKind::Signal));
    assert!(perms.hook_points.contains(&HookPoint::BeforeInfer));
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

    let tail = spool.read_tail_readonly(512);
    assert!(tail.text.contains("line-0199-中文输出"));
    assert_eq!(tail.next_offset, u64::try_from(full.len())?);
    assert!(!tail.has_more);

    let from_start = spool.read_from_offset_readonly(0, 256);
    assert_eq!(from_start.start_offset, 0);
    assert!(from_start.text.starts_with("line-0000-中文输出"));
    assert!(from_start.has_more);
    assert_eq!(from_start.skipped_bytes, 0);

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

    let (_, rec_entries, _) = dir.list_entries(None, true, Some(3), true, Some(50))?;
    assert!(rec_entries.iter().any(|e| e.path == ".hidden"));
    assert!(rec_entries.iter().any(|e| e.path == "src/nested/deep.txt"));

    let page1 = dir.read_file_slice("README.md", 0, 8)?;
    assert!(!page1.is_binary);
    assert!(page1.truncated);
    assert_eq!(page1.content.as_deref(), Some("Hello "));
    let page2 = dir.read_file_slice("README.md", u64::try_from(page1.bytes_read)?, 64)?;
    assert!(!page2.truncated);
    assert_eq!(page2.content.as_deref(), Some("世界\nLine 2\n"));

    let bin = dir.read_file_slice("chart.png", 0, 64)?;
    assert!(bin.is_binary);
    assert!(bin.content.is_none());
    assert_eq!(bin.mime, "image/png");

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

    let make_cfg = |ns: Option<&str>| -> Result<WorkspaceConfig, Box<dyn std::error::Error>> {
        let mut cfg = make_unit_config(ws.clone(), tmp.path().join("spools"), BTreeMap::new())?;
        cfg.control_namespace = ns.map(str::to_owned);
        Ok(cfg)
    };

    let custom = WorkspaceManager::new(make_cfg(Some("workspace-macbook"))?)?;
    assert_eq!(custom.control_namespace(), Some("workspace-macbook"));
    let specs = custom.control_services();
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].namespace, "workspace-macbook");
    assert_eq!(specs[0].actions.len(), 13);
    assert_eq!(custom.signal_specs().len(), 4);
    assert_eq!(custom.hooks().len(), 1);

    let cap_only = WorkspaceManager::new(make_cfg(None)?)?;
    assert_eq!(cap_only.control_namespace(), None);
    assert_eq!(cap_only.control_services(), []);
    assert_eq!(cap_only.signal_specs(), []);

    for bad in ["", "status", "BadNS", "ws_under"] {
        assert!(
            WorkspaceManager::new(make_cfg(Some(bad))?).is_err(),
            "invalid control namespace '{bad}' must be rejected"
        );
    }
    Ok(())
}

#[test]
fn workspace_capability_groups_and_surfaces_satisfy_agent_native_laws() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let ws = tmp.path().join("demo");
    std::fs::create_dir_all(&ws)?;
    let mut cfg = make_unit_config(ws, tmp.path().join("spools"), BTreeMap::new())?;
    cfg.allow_skill_write = true;
    let manager = WorkspaceManager::new(cfg)?;

    let forbidden_jargon = [
        "Zone 0",
        "Zone B0",
        "Zone 3A",
        "oom_score_adj",
        "cap-std",
        "Part::Blob",
        "OMS",
        "EventStore",
        "nono",
        "Seatbelt",
        "SBPL",
        "sandbox_init",
        "sandbox-exec",
        "confstr",
        "DARWIN_USER_TEMP_DIR",
    ];
    for raw_source in ["ext:workspace", "node:macbook"] {
        assert_agent_native_group_surface(&manager, raw_source, &forbidden_jargon)?;
    }

    let fg_xml = manager
        .render_workspace_context(&Actor::Foreground, &BTreeMap::new(), 4096)
        .ok_or("missing fg_xml")?;
    assert_no_forbidden_jargon("fg_xml", &fg_xml, &forbidden_jargon);
    Ok(())
}

fn assert_no_forbidden_jargon(context: &str, text: &str, forbidden: &[&str]) {
    for bad in forbidden {
        assert!(!text.contains(bad), "{context} leaked '{bad}': {text}");
    }
}

fn assert_agent_native_group_surface(
    manager: &WorkspaceManager,
    raw_source: &str,
    forbidden_jargon: &[&str],
) -> TestResult {
    use proto::capability::{
        encode_remote_capability_name, link_capability_template, link_schema_descriptions,
        namespace_remote_group,
    };

    let source_id = SourceId::new(raw_source)?;
    for group in manager.capability_groups() {
        let namespaced = namespace_remote_group(&source_id, &group.name);
        let raw_names: Vec<&str> = group.entries.iter().map(|e| e.name.as_str()).collect();

        let claim = group.claim.as_deref().ok_or("missing claim")?;
        let linked_claim = link_capability_template(claim, &namespaced, &raw_names);
        assert_eq!(linked_claim.unresolved, Vec::<String>::new());
        assert!(linked_claim.text.contains(&namespaced));
        assert_no_forbidden_jargon("claim", &linked_claim.text, forbidden_jargon);

        let inst = group
            .instructions
            .as_deref()
            .ok_or("missing instructions")?;
        let linked_inst = link_capability_template(inst, &namespaced, &raw_names);
        assert_eq!(linked_inst.unresolved, Vec::<String>::new());
        for tool in [
            TOOL_EXEC,
            TOOL_PROC,
            TOOL_PULL_BLOB,
            TOOL_PUSH_BLOB,
            TOOL_INSTALL_SKILL,
            TOOL_DELETE_SKILL,
        ] {
            let expected = encode_remote_capability_name(&source_id, "ws", tool);
            assert!(linked_inst.text.contains(&expected));
        }
        assert_no_forbidden_jargon("instructions", &linked_inst.text, forbidden_jargon);

        let proc_wire = encode_remote_capability_name(&source_id, "ws", TOOL_PROC);
        for entry in &group.entries {
            let desc = link_capability_template(&entry.description, &namespaced, &raw_names);
            assert_eq!(desc.unresolved, Vec::<String>::new());
            assert_no_forbidden_jargon(&entry.name, &desc.text, forbidden_jargon);
            let mut schema = entry.params_schema.clone();
            assert_eq!(
                link_schema_descriptions(&mut schema, &namespaced, &raw_names),
                Vec::<String>::new()
            );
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
    Ok(())
}

#[cfg(feature = "client")]
#[test]
fn workspace_cli_formatters_cover_durations_oom_signals_and_owners() -> TestResult {
    use om_ext_workspace::ProcessState;
    use om_ext_workspace::cli::ui::{
        format_actor_owner, format_duration_ms, format_process_exit, format_process_state,
    };
    use proto::ExtensionId;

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
fn sample_workspace_status_report() -> (
    om_ext_workspace::WorkspaceStatus,
    om_ext_workspace::WorkspaceStatusReport,
) {
    use om_ext_workspace::{
        SandboxLevel, SandboxReport, WorkspaceHealth, WorkspaceProbeSummary, WorkspaceStatus,
        WorkspaceStatusReport,
    };

    let ready_ws = WorkspaceStatus {
        workspace_id: DEFAULT_WORKSPACE_ID.to_owned(),
        name: Some("Default Home".to_owned()),
        root: "/workspace".to_owned(),
        extra_dirs: vec!["/workspace/shared".to_owned()],
        is_default: true,
        health: WorkspaceHealth::Ready,
        running_procs: 1,
        exited_procs: 3,
        created_at_ms: 1_700_000_000_000,
        updated_at_ms: 1_700_000_000_000,
        probe: Some(WorkspaceProbeSummary {
            root_name: "workspace".to_owned(),
            shell: "/bin/bash".to_owned(),
            is_git_repo: true,
            project_tags: vec!["git".to_owned(), "rust".to_owned()],
            guidance_files: vec!["AGENTS.md".to_owned()],
            manifests: vec!["Cargo.toml".to_owned()],
            available_tools: vec!["rg".to_owned(), "git".to_owned(), "cargo".to_owned()],
        }),
    };
    let degraded_ws = WorkspaceStatus {
        workspace_id: "usb-proj".to_owned(),
        name: Some("External Drive".to_owned()),
        root: "/Volumes/USB/proj".to_owned(),
        extra_dirs: Vec::new(),
        is_default: false,
        health: WorkspaceHealth::Unavailable {
            reason: "directory does not exist".to_owned(),
        },
        running_procs: 0,
        exited_procs: 0,
        created_at_ms: 1_700_000_000_000,
        updated_at_ms: 1_700_000_000_000,
        probe: None,
    };

    let report = WorkspaceStatusReport {
        node_id: "workspace".to_owned(),
        sandbox: SandboxReport {
            os: "linux".to_owned(),
            arch: "aarch64".to_owned(),
            requested_mode: SandboxMode::Auto,
            effective_level: SandboxLevel::LinuxLandlock,
            landlock_active: true,
            seatbelt_active: false,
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
        workspaces: vec![ready_ws.clone(), degraded_ws],
        running_procs: 1,
        exited_procs: 3,
    };
    (ready_ws, report)
}

#[cfg(feature = "client")]
#[test]
fn workspace_cli_renders_status_list_upsert_and_remove_views() {
    use host::theme::ColorMode;
    use om_ext_workspace::cli::ui::{
        render_workspace_list, render_workspace_remove, render_workspace_status,
        render_workspace_upsert,
    };
    use om_ext_workspace::{WorkspaceRemoveResponse, WorkspaceUpsertResponse};

    let (ready_ws, report) = sample_workspace_status_report();

    let styled = render_workspace_status(&report, ColorMode::Enabled, Some(140));
    assert!(styled.contains("linux_landlock"));
    assert!(styled.contains("landlock: on"));
    assert!(styled.contains("transient timeout"));
    assert!(styled.contains("/workspace (+1 extra)"));
    assert!(styled.contains("unavailable"));
    assert!(styled.contains("Config Rev"));

    let mut macos_report = report.clone();
    macos_report.sandbox = om_ext_workspace::SandboxReport {
        os: "macos".to_owned(),
        arch: "aarch64".to_owned(),
        requested_mode: SandboxMode::Strict,
        effective_level: om_ext_workspace::SandboxLevel::MacosSeatbelt,
        landlock_active: false,
        seatbelt_active: true,
        oom_score_adj_active: false,
        note: "macOS Seatbelt active".to_owned(),
    };
    let macos_view = render_workspace_status(&macos_report, ColorMode::Plain, Some(140));
    assert!(macos_view.contains("macos_seatbelt (seatbelt: on)"));
    assert!(!macos_view.contains("landlock:"));
    assert!(!macos_view.contains("oom_score_adj:"));

    let plain = render_workspace_status(&report, ColorMode::Plain, Some(140));
    assert!(!plain.contains("\x1b["));
    assert!(!plain.contains('╭'));
    assert!(plain.contains("rg git cargo"));

    let list_view = render_workspace_list(&report.workspaces, ColorMode::Plain, Some(140));
    assert!(list_view.contains("default*") && list_view.contains("usb-proj"));

    let upsert_view = render_workspace_upsert(
        &WorkspaceUpsertResponse {
            workspace: ready_ws,
            created: true,
        },
        ColorMode::Plain,
        Some(120),
    );
    assert!(upsert_view.contains("Registered workspace 'default'"));
    assert!(upsert_view.contains("/workspace/shared"));

    let rm_ok = render_workspace_remove(
        &WorkspaceRemoveResponse {
            workspace_id: "proj-a".to_owned(),
            removed: true,
            killed_procs: vec!["p2".to_owned()],
        },
        ColorMode::Plain,
    );
    assert!(rm_ok.contains("Removed workspace 'proj-a'") && rm_ok.contains("p2"));

    let rm_missing = render_workspace_remove(
        &WorkspaceRemoveResponse {
            workspace_id: "ghost".to_owned(),
            removed: false,
            killed_procs: Vec::new(),
        },
        ColorMode::Plain,
    );
    assert!(rm_missing.contains("not found"));
}

#[cfg(feature = "client")]
#[test]
fn workspace_cli_renders_procs_and_kill_across_widths_and_plain_mode() -> TestResult {
    use host::theme::ColorMode;
    use om_ext_workspace::cli::ui::{render_workspace_kill, render_workspace_procs};
    use om_ext_workspace::{ProcessState, ProcessSummary, WorkspaceKillReport};

    let empty = render_workspace_procs(&[], ColorMode::Plain, Some(100));
    assert!(!empty.contains("\x1b["));
    assert!(empty.contains("No active or retained"));

    let long_cmd = "echo step1\npython3 -c 'print(1234567890)' && uv run --with tabulate python script.py --verbose";
    let procs = vec![
        ProcessSummary {
            workspace_id: "proj-a".to_owned(),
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
            workspace_id: DEFAULT_WORKSPACE_ID.to_owned(),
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
    assert!(wide.contains("Workspace"));
    assert!(wide.contains("proj-a"));
    assert!(wide.contains("ws-verifier (bot_1796638952679_1)"));
    assert!(wide.contains("OOM"));
    assert!(!wide.contains("--verbose"));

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

#[cfg(feature = "client")]
#[test]
fn workspace_cli_renders_proc_detail_and_input_views() {
    use host::theme::ColorMode;
    use om_ext_workspace::cli::ui::{render_workspace_proc_detail, render_workspace_proc_input};
    use om_ext_workspace::{
        ProcessState, ProcessSummary, WorkspaceProcDetail, WorkspaceProcInputResponse,
    };

    let summary = ProcessSummary {
        workspace_id: "proj-a".to_owned(),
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
        spool_path: Some("/var/tmp/om-spool/proj-a/logs/p7.log".to_owned()),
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
    assert!(rendered_detail.contains("workspace: proj-a"));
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
            workspace_id: "proj-a".to_owned(),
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
    assert!(ls_out.contains("proj-a:.") && ls_out.contains("src/") && ls_out.contains("file*"));

    let bin_read = render_workspace_fs_read(
        &WorkspaceFsReadResponse {
            workspace_id: "proj-a".to_owned(),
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
    assert!(bin_read.contains("Binary file detected") && bin_read.contains("--workspace proj-a"));

    let exp = render_workspace_fs_export(
        &WorkspaceFsExportBlobResponse {
            workspace_id: "proj-a".to_owned(),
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
fn workspace_env_specs_are_unique() {
    let mut seen = std::collections::BTreeSet::new();
    for spec in om_ext_workspace::env::ENV_SPECS {
        assert!(
            seen.insert(spec.name),
            "duplicate ENV_SPECS entry '{}'",
            spec.name
        );
    }
}

#[cfg(feature = "host")]
#[test]
fn workspace_signals_contracts_and_seatbelt_redline_invariants() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let manager = WorkspaceManager::new(WorkspaceConfig {
        source_id: SourceId::new("ext:workspace-lab")?,
        default_workdir: tmp.path().join("default"),
        custom_claim: None,
        spool_dir: tmp.path().join("spools"),
        skills_dir: None,
        omachine: None,
        allow_skill_write: true,
        child_env: build_sanitized_child_env(std::iter::empty::<(String, String)>(), &[]),
        mirror_profile: MirrorProfile::Global,
        sandbox_mode: SandboxMode::None,
        self_exe: None,
        reap_on_bot_close: true,
        control_namespace: Some("workspace-lab".to_owned()),
        limits: WorkspaceLimits::default(),
    })?;

    let services = manager.control_services();
    assert_eq!(services.len(), 1);
    assert_eq!(
        services[0].interface,
        Some(proto::InterfaceContract::new(
            DEFAULT_WORKSPACE_CONTROL_NAMESPACE,
            proto::ContractVersion::new(1, 0),
        )?)
    );

    let signals = manager.signal_specs();
    assert_eq!(signals.len(), 4);
    let expected_contract = proto::SignalContract::new(
        DEFAULT_WORKSPACE_CONTROL_NAMESPACE,
        proto::ContractVersion::new(1, 0),
    )?;
    for sig in &signals {
        assert_eq!(
            sig.contract.as_ref(),
            Some(&expected_contract),
            "signal '{}' must declare signal:workspace@1.0 contract",
            sig.name
        );
    }

    // Seatbelt redline must protect trust.json and extensions.lock even under supervised spool
    // paths rooted inside ~/.o-machine-server/extensions/<id>/data/.
    let host_home = PathBuf::from("/Users/alice");
    let supervised_plan = om_ext_workspace::platform::build_macos_sandbox_plan(
        &om_ext_workspace::platform::LaunchSpec {
            command: "echo hi".to_owned(),
            cwd: PathBuf::from("/Users/alice/.o-machine-server/workspace"),
            workspace_root: PathBuf::from("/Users/alice/.o-machine-server/workspace"),
            extra_dirs: Vec::new(),
            home_dir: PathBuf::from(
                "/Users/alice/.o-machine-server/extensions/workspace/data/spools/default/home",
            ),
            temp_dir: PathBuf::from(
                "/Users/alice/.o-machine-server/extensions/workspace/data/spools/default/tmp/p1",
            ),
            skills_dir: None,
            spool_logs_dir: None,
            env: BTreeMap::new(),
            pipe_stdin: false,
            sandbox_mode: SandboxMode::Auto,
            self_exe: None,
            host_home: Some(host_home.clone()),
            darwin_temp_dirs: Vec::new(),
            call_bin_dir: None,
            call_bin_target_dir: None,
        },
    );
    assert!(
        !supervised_plan
            .deny_paths
            .contains(&host_home.join(".o-machine-server/extensions")),
        "Shadow-Guard must not shadow supervised extension data dir"
    );
    assert!(
        supervised_plan
            .deny_paths
            .contains(&host_home.join(".o-machine-server/extensions/trust.json"))
    );
    assert!(
        supervised_plan
            .deny_paths
            .contains(&host_home.join(".o-machine-server/extensions/extensions.lock"))
    );
    Ok(())
}

#[cfg(feature = "client")]
#[test]
fn workspace_cli_auto_resolves_injected_extension_id_namespace() -> TestResult {
    use clap::Parser as _;
    use om_ext_workspace::cli::WorkspaceCli;

    let mut cli = WorkspaceCli::try_parse_from(["om-workspace", "status"])?;
    assert_eq!(cli.namespace, None);
    cli.target.extension_id = Some("workspace-gpu".to_owned());
    assert_eq!(
        cli.target.resolve_control_namespace(
            cli.namespace.as_deref(),
            DEFAULT_WORKSPACE_CONTROL_NAMESPACE,
        ),
        "workspace-gpu"
    );
    let cli_explicit =
        WorkspaceCli::try_parse_from(["om-workspace", "--namespace", "workspace-lab", "status"])?;
    assert_eq!(
        cli_explicit.target.resolve_control_namespace(
            cli_explicit.namespace.as_deref(),
            DEFAULT_WORKSPACE_CONTROL_NAMESPACE,
        ),
        "workspace-lab"
    );
    Ok(())
}

#[test]
fn yield_ms_and_wait_ms_are_bounded_in_runtime_and_schema_and_fallback_config_validated()
-> TestResult {
    let limits = WorkspaceLimits::default();
    assert_eq!(
        limits.resolve_yield_duration(Some(u64::MAX)),
        Duration::from_millis(MAX_YIELD_MS)
    );
    assert_eq!(
        limits.resolve_wait_duration(Some(u64::MAX)),
        Duration::from_millis(MAX_WAIT_MS)
    );

    let tmp = tempfile::tempdir()?;
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws)?;
    let manager = WorkspaceManager::new(make_unit_config(
        ws.clone(),
        tmp.path().join("spools"),
        BTreeMap::new(),
    )?)?;
    let groups = manager.capability_groups();
    let exec_entry = groups[0]
        .entries
        .iter()
        .find(|e| e.name == TOOL_EXEC)
        .ok_or("missing exec entry")?;
    assert_eq!(
        exec_entry.params_schema["properties"]["yield_ms"]["maximum"].as_u64(),
        Some(MAX_YIELD_MS)
    );
    assert!(
        exec_entry.params_schema["properties"]["yield_ms"]["description"]
            .as_str()
            .is_some_and(|d| d.contains("yield_ms"))
    );
    let proc_entry = groups[0]
        .entries
        .iter()
        .find(|e| e.name == TOOL_PROC)
        .ok_or("missing proc entry")?;
    assert_eq!(
        proc_entry.params_schema["properties"]["wait_ms"]["maximum"].as_u64(),
        Some(MAX_WAIT_MS)
    );

    // Invalid startup fallback limits must be rejected eagerly by WorkspaceManager::new.
    let mut bad_yield_cfg =
        make_unit_config(ws.clone(), tmp.path().join("spools_bad1"), BTreeMap::new())?;
    bad_yield_cfg.limits.default_yield_ms = 5;
    assert!(matches!(
        WorkspaceManager::new(bad_yield_cfg),
        Err(WorkspaceError::InvalidArgument(_))
    ));

    let mut bad_conc_cfg = make_unit_config(ws, tmp.path().join("spools_bad2"), BTreeMap::new())?;
    bad_conc_cfg.limits.max_concurrent_procs = 99_999;
    assert!(matches!(
        WorkspaceManager::new(bad_conc_cfg),
        Err(WorkspaceError::InvalidArgument(_))
    ));
    Ok(())
}
