// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Bundled external AI coding-agent skills management:
//! `om agent-skills { list | read | status | sync | remove }`.
//!
//! Unlike `om skill` (which manages cloud-authoritative skills on the remote `oms` server's
//! `SkillRegistry`), `om agent-skills` distributes the compile-time embedded skills under
//! repository `skills/` to local AI coding-agent skill directories (`~/.claude/skills`,
//! `~/.codex/skills`, `~/.agents/skills`, `~/.cursor/skills`, `~/.gemini/antigravity/skills`)
//! and records a local `<cli-dir>/agent-skills.stamp` for zero-cost drift detection.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use clap::{Args, Subcommand, ValueEnum};
use host::fs::{ensure_secure_dir, normalize_lexical, write_bytes_atomic, write_json_atomic};
use host::theme::{
    muted, render_header, render_kv_table, render_table, success_badge, warning_badge,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::cli::ui::print_json;
use crate::env::{detect_color_mode, resolve_home_dir};
use crate::error::{CliError, Result};
use crate::layout::ClientLayout;

/// One compile-time embedded UTF-8 Markdown file inside a bundled external AI agent skill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BundledSkillFile {
    /// Skill-relative POSIX path (e.g. `"SKILL.md"` or `"references/updates-and-drift.md"`).
    pub path: &'static str,
    /// Raw UTF-8 Markdown content embedded from repository `skills/`.
    pub content: &'static str,
}

/// One compile-time embedded external AI coding-agent skill distributed inside `om`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BundledSkill {
    /// Canonical skill directory & YAML frontmatter name (e.g. `"omachine-shared"`).
    pub name: &'static str,
    /// Concise one-line description shown in `om agent-skills list`.
    pub summary: &'static str,
    /// Embedded files belonging to this skill (`SKILL.md` first, followed by `references/*.md`).
    pub files: &'static [BundledSkillFile],
}

/// Compile-time embedded external AI coding-agent skills bundled into `om`.
pub const BUNDLED_SKILLS: &[BundledSkill] = &[
    BundledSkill {
        name: "omachine-shared",
        summary: "Shared CLI contract: live introspection, --json, secrets, confirmations, and stderr drift notices",
        files: &[
            BundledSkillFile {
                path: "SKILL.md",
                content: include_str!("../../../../skills/omachine-shared/SKILL.md"),
            },
            BundledSkillFile {
                path: "references/output-and-introspection.md",
                content: include_str!(
                    "../../../../skills/omachine-shared/references/output-and-introspection.md"
                ),
            },
            BundledSkillFile {
                path: "references/security-and-approvals.md",
                content: include_str!(
                    "../../../../skills/omachine-shared/references/security-and-approvals.md"
                ),
            },
            BundledSkillFile {
                path: "references/updates-and-drift.md",
                content: include_str!(
                    "../../../../skills/omachine-shared/references/updates-and-drift.md"
                ),
            },
        ],
    },
    BundledSkill {
        name: "omachine-setup",
        summary: "Installation, VPS/local deployment, pairing, 4-slot model routing, and core extension onboarding",
        files: &[
            BundledSkillFile {
                path: "SKILL.md",
                content: include_str!("../../../../skills/omachine-setup/SKILL.md"),
            },
            BundledSkillFile {
                path: "references/install-and-deploy.md",
                content: include_str!(
                    "../../../../skills/omachine-setup/references/install-and-deploy.md"
                ),
            },
            BundledSkillFile {
                path: "references/initial-configuration.md",
                content: include_str!(
                    "../../../../skills/omachine-setup/references/initial-configuration.md"
                ),
            },
        ],
    },
    BundledSkill {
        name: "omachine-ops",
        summary: "Day-2 models, extensions/MCP, Embodied bodies, cloud skills, diagnostics, and backups",
        files: &[
            BundledSkillFile {
                path: "SKILL.md",
                content: include_str!("../../../../skills/omachine-ops/SKILL.md"),
            },
            BundledSkillFile {
                path: "references/models-and-config.md",
                content: include_str!(
                    "../../../../skills/omachine-ops/references/models-and-config.md"
                ),
            },
            BundledSkillFile {
                path: "references/extensions-and-mcp.md",
                content: include_str!(
                    "../../../../skills/omachine-ops/references/extensions-and-mcp.md"
                ),
            },
            BundledSkillFile {
                path: "references/embodied-and-skills.md",
                content: include_str!(
                    "../../../../skills/omachine-ops/references/embodied-and-skills.md"
                ),
            },
            BundledSkillFile {
                path: "references/diagnostics-and-chat.md",
                content: include_str!(
                    "../../../../skills/omachine-ops/references/diagnostics-and-chat.md"
                ),
            },
        ],
    },
];

/// Local target AI coding-agent skill directory selector.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum AgentSkillTarget {
    /// Detect installed AI agent tool directories on this machine (fallback: `~/.agents/skills`).
    #[default]
    Auto,
    /// Claude Code (`~/.claude/skills`).
    Claude,
    /// `OpenAI` Codex (`~/.codex/skills`).
    Codex,
    /// Cross-agent standard directory (`~/.agents/skills`).
    Agents,
    /// Cursor (`~/.cursor/skills`).
    Cursor,
    /// Google Antigravity (`~/.gemini/antigravity/skills`).
    Antigravity,
    /// All five standard local AI agent skill directories.
    All,
}

/// Subcommands under `om agent-skills`.
#[derive(Debug, Subcommand)]
pub enum AgentSkillsCommand {
    /// List all bundled external AI coding-agent skills embedded in this `om` binary.
    List,
    /// Print the raw Markdown of a bundled skill (`SKILL.md` by default or `references/<file>.md`).
    Read(AgentSkillsReadArgs),
    /// Inspect local sync stamp, CLI version parity, and detected agent skill directories.
    Status,
    /// Atomically install or refresh bundled skills into local AI coding-agent skill directories.
    Sync(AgentSkillsSyncArgs),
    /// Remove bundled `omachine-*` skill directories from local AI coding-agent skill directories.
    Remove(AgentSkillsRemoveArgs),
}

/// CLI arguments for `om agent-skills read`.
#[derive(Debug, Args)]
pub struct AgentSkillsReadArgs {
    /// Bundled skill name (`omachine-shared`, `omachine-setup`, or `omachine-ops`).
    pub skill: String,
    /// Optional relative file path inside the skill (defaults to `SKILL.md`).
    pub file: Option<String>,
}

/// CLI arguments for `om agent-skills sync`.
#[derive(Debug, Args)]
pub struct AgentSkillsSyncArgs {
    /// Local AI agent target directory preset (ignored when `--dir` is provided).
    #[arg(long, value_enum, default_value_t = AgentSkillTarget::Auto)]
    pub target: AgentSkillTarget,
    /// Explicit destination skills directory (repeatable; overrides `--target`).
    #[arg(long = "dir")]
    pub dirs: Vec<PathBuf>,
    /// Rewrite every skill file even when on-disk bytes already match this CLI version.
    #[arg(long)]
    pub force: bool,
}

/// CLI arguments for `om agent-skills remove`.
#[derive(Debug, Args)]
pub struct AgentSkillsRemoveArgs {
    /// Local AI agent target directory preset (ignored when `--dir` is provided).
    #[arg(long, value_enum, default_value_t = AgentSkillTarget::Auto)]
    pub target: AgentSkillTarget,
    /// Explicit destination skills directory (repeatable; overrides `--target`).
    #[arg(long = "dir")]
    pub dirs: Vec<PathBuf>,
}

/// Persisted metadata stored in `<cli-dir>/agent-skills.stamp`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSkillsStamp {
    /// Version of `om` that last synced local agent skills.
    pub cli_version: String,
    /// Unix epoch milliseconds of the last sync.
    pub synced_at_ms: i64,
    /// Sorted names of bundled skills written.
    pub skills: Vec<String>,
    /// Normalized target skill directories synced.
    pub targets: Vec<PathBuf>,
}

/// Local drift summary returned by [`check_local_skills_drift`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LocalSkillsDrift {
    /// Running `om` binary version.
    pub cli_version: String,
    /// Older or mismatched version recorded in `agent-skills.stamp`.
    pub stamped_version: String,
}

/// Sync state reported by `om agent-skills status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentSkillsSyncState {
    /// No local sync stamp exists yet.
    NotInstalled,
    /// Synced stamp matches the running `om` CLI version.
    Synced,
    /// Synced stamp was written by a different `om` CLI version.
    Outdated,
}

impl AgentSkillsSyncState {
    /// Concise human-readable status label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotInstalled => "not_installed",
            Self::Synced => "synced",
            Self::Outdated => "outdated",
        }
    }
}

/// Machine-readable report returned by [`inspect_agent_skills_status`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentSkillsStatusReport {
    /// Running `om` CLI version.
    pub cli_version: String,
    /// Synced version recorded in `agent-skills.stamp`, if present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stamped_version: Option<String>,
    /// Current synchronization state (`not_installed`, `synced`, or `outdated`).
    pub status: AgentSkillsSyncState,
    /// Path to `<cli-dir>/agent-skills.stamp`.
    pub stamp_path: PathBuf,
    /// Target directories recorded in the stamp.
    pub synced_targets: Vec<PathBuf>,
    /// Auto-detected standard agent skill directories currently present on disk.
    pub detected_targets: Vec<PathBuf>,
    /// Names of skills bundled into this `om` binary.
    pub bundled_skills: Vec<String>,
}

/// Machine-readable report returned by [`sync_agent_skills`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentSkillsSyncReport {
    /// Running `om` CLI version stamped onto disk.
    pub cli_version: String,
    /// Normalized destination directories synced.
    pub targets: Vec<PathBuf>,
    /// Names of bundled skills synced.
    pub skills: Vec<String>,
    /// Number of files written or updated.
    pub files_written: usize,
    /// Number of files already identical on disk and skipped.
    pub files_unchanged: usize,
    /// Number of stale leftover Markdown files removed inside `omachine-*` skill directories.
    pub stale_files_removed: usize,
    /// Path to updated `<cli-dir>/agent-skills.stamp`.
    pub stamp_path: PathBuf,
}

/// Machine-readable report returned by [`remove_agent_skills`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentSkillsRemoveReport {
    /// Target directories inspected.
    pub targets: Vec<PathBuf>,
    /// Concrete `<target>/<skill>` directories removed from disk.
    pub removed_dirs: Vec<PathBuf>,
    /// Remaining target directories recorded in `agent-skills.stamp` (empty means stamp deleted).
    pub remaining_targets: Vec<PathBuf>,
}

/// Executes an `om agent-skills` subcommand.
pub fn run_agent_skills(cli_dir: &Path, cmd: AgentSkillsCommand, json_out: bool) -> Result<()> {
    let layout = ClientLayout::new(cli_dir);
    match cmd {
        AgentSkillsCommand::List => run_list(json_out),
        AgentSkillsCommand::Read(args) => run_read(&args, json_out),
        AgentSkillsCommand::Status => run_status(&layout, json_out),
        AgentSkillsCommand::Sync(args) => run_sync(&layout, &args, json_out),
        AgentSkillsCommand::Remove(args) => run_remove(&layout, &args, json_out),
    }
}

/// Looks up a bundled skill by canonical name.
#[must_use]
pub fn find_bundled_skill(name: &str) -> Option<&'static BundledSkill> {
    let trimmed = name.trim();
    BUNDLED_SKILLS.iter().find(|skill| skill.name == trimmed)
}

/// Looks up one embedded file inside a bundled skill (`"SKILL.md"` by default).
#[must_use]
pub fn find_bundled_skill_file(
    skill: &'static BundledSkill,
    rel_path: Option<&str>,
) -> Option<&'static BundledSkillFile> {
    let requested = rel_path.map_or("SKILL.md", str::trim);
    let normalized = requested.strip_prefix("./").unwrap_or(requested);
    skill
        .files
        .iter()
        .find(|file| file.path == normalized)
        .or_else(|| {
            let with_ref = format!("references/{normalized}");
            skill.files.iter().find(|file| file.path == with_ref)
        })
}

/// Reads `<cli-dir>/agent-skills.stamp` if present and valid.
#[must_use]
pub fn read_agent_skills_stamp(layout: &ClientLayout) -> Option<AgentSkillsStamp> {
    let raw = fs::read(layout.agent_skills_stamp_path()).ok()?;
    serde_json::from_slice(&raw).ok()
}

/// Performs a pure local `<1ms` drift check comparing `agent-skills.stamp` to this binary's version.
///
/// Returns `None` when no stamp exists (the user has not opted into local skill syncing) or when
/// the stamped version already matches `CARGO_PKG_VERSION`.
#[must_use]
pub fn check_local_skills_drift(layout: &ClientLayout) -> Option<LocalSkillsDrift> {
    let stamp = read_agent_skills_stamp(layout)?;
    let cli_version = env!("CARGO_PKG_VERSION");
    if stamp.cli_version == cli_version {
        return None;
    }
    Some(LocalSkillsDrift {
        cli_version: cli_version.to_owned(),
        stamped_version: stamp.cli_version,
    })
}

/// Computes local agent skills sync status against `layout` and an optional home directory.
#[must_use]
pub fn inspect_agent_skills_status(
    layout: &ClientLayout,
    home_dir: Option<&Path>,
) -> AgentSkillsStatusReport {
    let cli_version = env!("CARGO_PKG_VERSION").to_owned();
    let stamp = read_agent_skills_stamp(layout);
    let (stamped_version, status, synced_targets) = match stamp {
        None => (None, AgentSkillsSyncState::NotInstalled, Vec::new()),
        Some(s) => {
            let state = if s.cli_version == cli_version {
                AgentSkillsSyncState::Synced
            } else {
                AgentSkillsSyncState::Outdated
            };
            (Some(s.cli_version), state, s.targets)
        }
    };
    let detected_targets = home_dir
        .map(detect_existing_standard_targets)
        .unwrap_or_default();
    AgentSkillsStatusReport {
        cli_version,
        stamped_version,
        status,
        stamp_path: layout.agent_skills_stamp_path(),
        synced_targets,
        detected_targets,
        bundled_skills: BUNDLED_SKILLS
            .iter()
            .map(|skill| skill.name.to_owned())
            .collect(),
    }
}

/// Synchronizes all bundled skills into the resolved destination directories and writes the stamp.
pub fn sync_agent_skills(
    layout: &ClientLayout,
    target: AgentSkillTarget,
    custom_dirs: &[PathBuf],
    force: bool,
    home_dir: Option<&Path>,
) -> Result<AgentSkillsSyncReport> {
    let targets = resolve_target_dirs(target, custom_dirs, home_dir)?;
    sync_agent_skills_to_dirs(layout, &targets, force)
}

/// Synchronizes all bundled skills directly into explicit destination directories and updates the stamp.
pub fn sync_agent_skills_to_dirs(
    layout: &ClientLayout,
    raw_targets: &[PathBuf],
    force: bool,
) -> Result<AgentSkillsSyncReport> {
    if raw_targets.is_empty() {
        return Err(CliError::InvalidArgument(
            "at least one destination directory is required for agent-skills sync".to_owned(),
        ));
    }
    let targets = deduplicate_paths(raw_targets)?;
    let mut files_written = 0usize;
    let mut files_unchanged = 0usize;
    let mut stale_files_removed = 0usize;

    for target_dir in &targets {
        fs::create_dir_all(target_dir)?;
        for skill in BUNDLED_SKILLS {
            let skill_dir = target_dir.join(skill.name);
            fs::create_dir_all(&skill_dir)?;
            let mut expected_paths = BTreeSet::new();
            for file in skill.files {
                let dest = skill_dir.join(file.path);
                expected_paths.insert(normalize_lexical(&dest));
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent)?;
                }
                let needs_write = force
                    || fs::read(&dest).map_or(true, |existing| {
                        existing.as_slice() != file.content.as_bytes()
                    });
                if needs_write {
                    write_bytes_atomic(&dest, file.content.as_bytes())?;
                    files_written += 1;
                } else {
                    files_unchanged += 1;
                }
            }
            stale_files_removed += prune_stale_markdown_files(&skill_dir, &expected_paths);
        }
    }

    ensure_secure_dir(layout.root_dir())?;
    let mut merged_targets: BTreeSet<PathBuf> = BTreeSet::new();
    if let Some(existing) = read_agent_skills_stamp(layout) {
        for prev in existing.targets {
            if BUNDLED_SKILLS
                .iter()
                .all(|skill| prev.join(skill.name).join("SKILL.md").is_file())
            {
                merged_targets.insert(normalize_lexical(&prev));
            }
        }
    }
    for dir in &targets {
        merged_targets.insert(dir.clone());
    }

    let skill_names: Vec<String> = BUNDLED_SKILLS
        .iter()
        .map(|skill| skill.name.to_owned())
        .collect();
    let stamp = AgentSkillsStamp {
        cli_version: env!("CARGO_PKG_VERSION").to_owned(),
        synced_at_ms: now_epoch_ms(),
        skills: skill_names.clone(),
        targets: merged_targets.into_iter().collect(),
    };
    let stamp_path = layout.agent_skills_stamp_path();
    write_json_atomic(&stamp_path, &stamp)?;

    Ok(AgentSkillsSyncReport {
        cli_version: stamp.cli_version,
        targets,
        skills: skill_names,
        files_written,
        files_unchanged,
        stale_files_removed,
        stamp_path,
    })
}

/// Removes bundled `omachine-*` skill directories from the resolved targets and updates the stamp.
pub fn remove_agent_skills(
    layout: &ClientLayout,
    target: AgentSkillTarget,
    custom_dirs: &[PathBuf],
    home_dir: Option<&Path>,
) -> Result<AgentSkillsRemoveReport> {
    let targets = if custom_dirs.is_empty() && matches!(target, AgentSkillTarget::Auto) {
        let mut combined: Vec<PathBuf> = read_agent_skills_stamp(layout)
            .map(|s| s.targets)
            .unwrap_or_default();
        if let Some(home) = home_dir {
            combined.extend(detect_existing_standard_targets(home));
        }
        if combined.is_empty() {
            resolve_target_dirs(target, custom_dirs, home_dir)?
        } else {
            deduplicate_paths(&combined)?
        }
    } else {
        resolve_target_dirs(target, custom_dirs, home_dir)?
    };

    let mut removed_dirs = Vec::new();
    for target_dir in &targets {
        for skill in BUNDLED_SKILLS {
            let skill_dir = target_dir.join(skill.name);
            if skill_dir.exists() {
                fs::remove_dir_all(&skill_dir)?;
                removed_dirs.push(skill_dir);
            }
        }
    }

    let removed_target_set: BTreeSet<PathBuf> = targets.iter().cloned().collect();
    let stamp_path = layout.agent_skills_stamp_path();
    let mut remaining_targets = Vec::new();
    if let Some(mut stamp) = read_agent_skills_stamp(layout) {
        stamp.targets.retain(|dir| {
            let norm = normalize_lexical(dir);
            !removed_target_set.contains(&norm)
                && BUNDLED_SKILLS
                    .iter()
                    .any(|skill| norm.join(skill.name).exists())
        });
        if stamp.targets.is_empty() {
            let _ = fs::remove_file(&stamp_path);
        } else {
            remaining_targets.clone_from(&stamp.targets);
            write_json_atomic(&stamp_path, &stamp)?;
        }
    }

    Ok(AgentSkillsRemoveReport {
        targets,
        removed_dirs,
        remaining_targets,
    })
}

/// Resolves standard local AI coding-agent skill directories for `target`.
pub fn resolve_target_dirs(
    target: AgentSkillTarget,
    custom_dirs: &[PathBuf],
    home_dir: Option<&Path>,
) -> Result<Vec<PathBuf>> {
    if !custom_dirs.is_empty() {
        return deduplicate_paths(custom_dirs);
    }
    let home = home_dir.ok_or_else(|| {
        CliError::Config(
            "cannot resolve user home directory (HOME/USERPROFILE unset); pass --dir <PATH>"
                .to_owned(),
        )
    })?;
    let dirs = match target {
        AgentSkillTarget::Claude => vec![home.join(".claude").join("skills")],
        AgentSkillTarget::Codex => vec![home.join(".codex").join("skills")],
        AgentSkillTarget::Agents => vec![home.join(".agents").join("skills")],
        AgentSkillTarget::Cursor => vec![home.join(".cursor").join("skills")],
        AgentSkillTarget::Antigravity => {
            vec![home.join(".gemini").join("antigravity").join("skills")]
        }
        AgentSkillTarget::All => all_standard_targets(home),
        AgentSkillTarget::Auto => {
            let detected = detect_existing_standard_targets(home);
            if detected.is_empty() {
                vec![home.join(".agents").join("skills")]
            } else {
                detected
            }
        }
    };
    deduplicate_paths(&dirs)
}

fn all_standard_targets(home: &Path) -> Vec<PathBuf> {
    vec![
        home.join(".claude").join("skills"),
        home.join(".codex").join("skills"),
        home.join(".agents").join("skills"),
        home.join(".cursor").join("skills"),
        home.join(".gemini").join("antigravity").join("skills"),
    ]
}

fn detect_existing_standard_targets(home: &Path) -> Vec<PathBuf> {
    let candidates = [
        (home.join(".claude"), home.join(".claude").join("skills")),
        (home.join(".codex"), home.join(".codex").join("skills")),
        (home.join(".agents"), home.join(".agents").join("skills")),
        (home.join(".cursor"), home.join(".cursor").join("skills")),
        (
            home.join(".gemini").join("antigravity"),
            home.join(".gemini").join("antigravity").join("skills"),
        ),
    ];
    candidates
        .into_iter()
        .filter(|(parent, skills_dir)| parent.is_dir() || skills_dir.is_dir())
        .map(|(_, skills_dir)| normalize_lexical(&skills_dir))
        .collect()
}

fn deduplicate_paths(paths: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for raw in paths {
        if raw.as_os_str().is_empty() {
            return Err(CliError::InvalidArgument(
                "skill target directory path must not be empty".to_owned(),
            ));
        }
        let norm = normalize_lexical(raw);
        if seen.insert(norm.clone()) {
            out.push(norm);
        }
    }
    Ok(out)
}

fn prune_stale_markdown_files(skill_dir: &Path, expected_paths: &BTreeSet<PathBuf>) -> usize {
    let mut removed = 0usize;
    let mut stack = vec![skill_dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = normalize_lexical(&entry.path());
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().and_then(|e| e.to_str()) == Some("md")
                && !expected_paths.contains(&path)
                && fs::remove_file(&path).is_ok()
            {
                removed += 1;
            }
        }
    }
    removed
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

fn run_list(json_out: bool) -> Result<()> {
    if json_out {
        let skills: Vec<serde_json::Value> = BUNDLED_SKILLS
            .iter()
            .map(|skill| {
                json!({
                    "name": skill.name,
                    "summary": skill.summary,
                    "files": skill.files.iter().map(|f| f.path).collect::<Vec<_>>(),
                })
            })
            .collect();
        print_json(&json!({
            "cli_version": env!("CARGO_PKG_VERSION"),
            "skills": skills,
        }))?;
        return Ok(());
    }
    let mode = detect_color_mode();
    println!(
        "{}",
        render_header(
            &format!("Bundled Agent Skills (v{})", env!("CARGO_PKG_VERSION")),
            mode
        )
    );
    let rows: Vec<Vec<String>> = BUNDLED_SKILLS
        .iter()
        .map(|skill| {
            vec![
                skill.name.to_owned(),
                skill.files.len().to_string(),
                skill.summary.to_owned(),
            ]
        })
        .collect();
    println!(
        "{}",
        render_table(&["Skill", "Files", "Summary"], &rows, &[1], mode)
    );
    println!(
        "{}",
        muted(
            "Inspect with `om agent-skills read <skill> [file]` or install locally with `om agent-skills sync`.",
            mode
        )
    );
    Ok(())
}

fn run_read(args: &AgentSkillsReadArgs, json_out: bool) -> Result<()> {
    let skill = find_bundled_skill(&args.skill).ok_or_else(|| {
        let names = BUNDLED_SKILLS
            .iter()
            .map(|s| s.name)
            .collect::<Vec<_>>()
            .join(", ");
        CliError::InvalidArgument(format!(
            "unknown bundled agent skill '{}' (available: {names})",
            args.skill
        ))
    })?;
    let file = find_bundled_skill_file(skill, args.file.as_deref()).ok_or_else(|| {
        let paths = skill
            .files
            .iter()
            .map(|f| f.path)
            .collect::<Vec<_>>()
            .join(", ");
        CliError::InvalidArgument(format!(
            "file '{}' not found in bundled skill '{}' (available: {paths})",
            args.file.as_deref().unwrap_or("SKILL.md"),
            skill.name
        ))
    })?;

    if json_out {
        print_json(&json!({
            "cli_version": env!("CARGO_PKG_VERSION"),
            "skill": skill.name,
            "file": file.path,
            "content": file.content,
        }))?;
    } else {
        print!("{}", file.content);
        if !file.content.ends_with('\n') {
            println!();
        }
    }
    Ok(())
}

fn run_status(layout: &ClientLayout, json_out: bool) -> Result<()> {
    let home = resolve_home_dir();
    let report = inspect_agent_skills_status(layout, home.as_deref());
    if json_out {
        print_json(&report)?;
        return Ok(());
    }
    let mode = detect_color_mode();
    let status_display = match report.status {
        AgentSkillsSyncState::Synced => success_badge("synced", mode),
        AgentSkillsSyncState::Outdated => warning_badge(
            &format!(
                "outdated (stamped v{}, run `om agent-skills sync`)",
                report.stamped_version.as_deref().unwrap_or("?")
            ),
            mode,
        ),
        AgentSkillsSyncState::NotInstalled => {
            muted("not installed (run `om agent-skills sync`)", mode)
        }
    };
    let fmt_paths = |paths: &[PathBuf]| -> String {
        if paths.is_empty() {
            "<none>".to_owned()
        } else {
            paths
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        }
    };
    let rows = vec![
        ("CLI Version", format!("v{}", report.cli_version)),
        ("Status", status_display),
        (
            "Stamped Version",
            report
                .stamped_version
                .as_deref()
                .map_or_else(|| "<none>".to_owned(), |v| format!("v{v}")),
        ),
        ("Bundled Skills", report.bundled_skills.join(", ")),
        ("Synced Targets", fmt_paths(&report.synced_targets)),
        ("Detected Targets", fmt_paths(&report.detected_targets)),
        ("Stamp Path", report.stamp_path.display().to_string()),
    ];
    println!("{}", render_header("Local Agent Skills Status", mode));
    println!("{}", render_kv_table(&rows, mode));
    Ok(())
}

fn run_sync(layout: &ClientLayout, args: &AgentSkillsSyncArgs, json_out: bool) -> Result<()> {
    let home = resolve_home_dir();
    let report = sync_agent_skills(layout, args.target, &args.dirs, args.force, home.as_deref())?;
    if json_out {
        print_json(&report)?;
        return Ok(());
    }
    let mode = detect_color_mode();
    println!(
        "{}",
        success_badge(
            &format!(
                "Synced {} bundled agent skills (v{}) to {} target(s) ({} written, {} unchanged).",
                report.skills.len(),
                report.cli_version,
                report.targets.len(),
                report.files_written,
                report.files_unchanged
            ),
            mode
        )
    );
    for dir in &report.targets {
        println!("  - {}", dir.display());
    }
    Ok(())
}

fn run_remove(layout: &ClientLayout, args: &AgentSkillsRemoveArgs, json_out: bool) -> Result<()> {
    let home = resolve_home_dir();
    let report = remove_agent_skills(layout, args.target, &args.dirs, home.as_deref())?;
    if json_out {
        print_json(&report)?;
        return Ok(());
    }
    let mode = detect_color_mode();
    if report.removed_dirs.is_empty() {
        println!(
            "{}",
            muted(
                "No bundled O-Machine agent skills found in target directories.",
                mode
            )
        );
    } else {
        println!(
            "{}",
            success_badge(
                &format!(
                    "Removed {} bundled agent skill director(ies).",
                    report.removed_dirs.len()
                ),
                mode
            )
        );
        for dir in &report.removed_dirs {
            println!("  - {}", dir.display());
        }
    }
    Ok(())
}
