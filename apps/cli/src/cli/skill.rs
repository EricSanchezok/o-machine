// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Cloud-authoritative Skill catalog management: `om skill { list | inspect | install | delete }`.

use std::path::{Path, PathBuf};

use bytes::Bytes;
use clap::{Args, Subcommand};
use host::theme::{success_badge, warning_badge};
use proto::skill::{
    MAX_SKILL_FILES, MAX_SKILL_TOTAL_BYTES, SKILL_ENTRY_FILE, is_valid_skill_file_path,
    is_valid_skill_name,
};
use sdk::{CancelToken, LocalSkillFile, OMachineClient, parse_skill_frontmatter};
use serde_json::json;

use crate::cli::attach::infer_mime_type;
use crate::cli::ui::{print_json, print_skill_inspect, print_skills_table};
use crate::env::detect_color_mode;
use crate::error::{CliError, Result};
use crate::target::{ConnectionTarget, TargetOptions};

const IGNORED_SKILL_ENTRIES: &[&str] = &[".git", ".DS_Store", "Thumbs.db"];

/// Subcommands under `om skill`.
#[derive(Debug, Subcommand)]
pub enum SkillCommand {
    /// List all cloud-authoritative skills registered on the connected server.
    List,
    /// Inspect one skill's metadata, file manifest, and optional file contents.
    Inspect(SkillInspectArgs),
    /// Install or incrementally update a skill from a local directory or single `SKILL.md` file.
    Install(SkillInstallArgs),
    /// Remove a cloud-authoritative skill by name.
    Delete(SkillDeleteArgs),
}

/// CLI arguments for `om skill inspect`.
#[derive(Debug, Args)]
pub struct SkillInspectArgs {
    /// Target skill identifier (e.g. `pdf-report`).
    pub name: String,
    /// Download and display UTF-8 file content (`SKILL.md` by default, or pass a relative path).
    #[arg(long, num_args = 0..=1, default_missing_value = SKILL_ENTRY_FILE, value_name = "PATH")]
    pub content: Option<String>,
}

/// CLI arguments for `om skill install`.
#[derive(Debug, Args)]
pub struct SkillInstallArgs {
    /// Path to a local skill directory (containing `SKILL.md`) or a single Markdown file.
    pub path: PathBuf,
    /// Override the skill identifier (defaults to `SKILL.md` frontmatter `name` or directory name).
    #[arg(long)]
    pub name: Option<String>,
    /// Override the Tier-1 description (defaults to `SKILL.md` frontmatter `description`).
    #[arg(long)]
    pub description: Option<String>,
}

/// CLI arguments for `om skill delete`.
#[derive(Debug, Args)]
pub struct SkillDeleteArgs {
    /// Identifier of the skill to remove.
    pub name: String,
}

/// Executes a `skill` subcommand.
pub async fn run_skill(
    target_opts: &TargetOptions,
    cmd: SkillCommand,
    json_out: bool,
) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    match cmd {
        SkillCommand::List => handle_list(&target.client, json_out).await,
        SkillCommand::Inspect(args) => handle_inspect(&target.client, args, json_out).await,
        SkillCommand::Install(args) => handle_install(&target.client, args, json_out).await,
        SkillCommand::Delete(args) => handle_delete(&target.client, args, json_out).await,
    }
}

async fn handle_list(client: &OMachineClient, json_out: bool) -> Result<()> {
    let resp = client.skills().list(None).await?;
    if json_out {
        print_json(&resp)?;
    } else {
        print_skills_table(&resp.skills, &resp.root_sha256);
    }
    Ok(())
}

async fn handle_inspect(
    client: &OMachineClient,
    args: SkillInspectArgs,
    json_out: bool,
) -> Result<()> {
    let Some(skill) = client.skills().get(&args.name).await? else {
        return Err(CliError::Gateway(sdk::GatewayError::NotFound(format!(
            "skill '{}' not found",
            args.name
        ))));
    };

    let content_pair = if let Some(rel_path) = args.content {
        let entry = skill
            .files
            .iter()
            .find(|f| f.path == rel_path)
            .ok_or_else(|| {
                CliError::InvalidArgument(format!(
                    "file '{rel_path}' not found inside skill '{}'",
                    skill.name
                ))
            })?;
        let blob = client.blobs().download(&entry.blob_id).await?;
        let text = String::from_utf8(blob.bytes.to_vec()).map_err(|_| {
            CliError::InvalidArgument(format!(
                "file '{rel_path}' inside skill '{}' is binary (non-UTF-8)",
                skill.name
            ))
        })?;
        Some((rel_path, text))
    } else {
        None
    };

    if json_out {
        let mut out = json!({ "skill": skill });
        if let Some((path, text)) = content_pair {
            out["content_path"] = json!(path);
            out["content"] = json!(text);
        }
        print_json(&out)?;
    } else {
        let borrowed = content_pair
            .as_ref()
            .map(|(path, text)| (path.as_str(), text.as_str()));
        print_skill_inspect(&skill, borrowed);
    }
    Ok(())
}

async fn handle_install(
    client: &OMachineClient,
    args: SkillInstallArgs,
    json_out: bool,
) -> Result<()> {
    let source_path = args.path.clone();
    let files = tokio::task::spawn_blocking(move || collect_local_skill_files(&source_path))
        .await
        .map_err(|err| CliError::InvalidArgument(format!("skill scan task failed: {err}")))??;

    let entry_file = files
        .iter()
        .find(|f| f.path == SKILL_ENTRY_FILE)
        .ok_or_else(|| {
            CliError::InvalidArgument(format!(
                "skill source '{}' must contain '{SKILL_ENTRY_FILE}'",
                args.path.display()
            ))
        })?;
    let entry_text = std::str::from_utf8(&entry_file.bytes).map_err(|_| {
        CliError::InvalidArgument(format!(
            "'{SKILL_ENTRY_FILE}' in '{}' must be valid UTF-8",
            args.path.display()
        ))
    })?;
    let fm = parse_skill_frontmatter(entry_text);

    let fallback_name = args
        .path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let name = args
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or(fm.name)
        .or(fallback_name)
        .ok_or_else(|| {
            CliError::InvalidArgument(
                "cannot infer skill name; pass --name or declare 'name:' in SKILL.md frontmatter"
                    .to_owned(),
            )
        })?;
    if !is_valid_skill_name(&name) {
        return Err(CliError::InvalidArgument(format!(
            "invalid skill name '{name}' (must be 1..=64 lowercase ASCII [a-z0-9-])"
        )));
    }

    let description = args
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or(fm.description)
        .ok_or_else(|| {
            CliError::InvalidArgument(
                "missing skill description; pass --description or declare 'description:' in SKILL.md frontmatter"
                    .to_owned(),
            )
        })?;

    let outcome = client
        .skills()
        .put_tree(&name, &description, files, &CancelToken::new())
        .await?;

    if json_out {
        print_json(&json!({
            "skill": outcome.skill,
            "uploaded_files": outcome.uploaded_files,
            "reused_files": outcome.reused_files,
        }))?;
    } else {
        let mode = detect_color_mode();
        println!(
            "{}",
            success_badge(
                &format!(
                    "Installed skill '{}' ({} file(s): {} uploaded, {} reused).",
                    outcome.skill.name,
                    outcome.skill.files.len(),
                    outcome.uploaded_files,
                    outcome.reused_files,
                ),
                mode
            )
        );
    }
    Ok(())
}

async fn handle_delete(
    client: &OMachineClient,
    args: SkillDeleteArgs,
    json_out: bool,
) -> Result<()> {
    let deleted = client.skills().delete(&args.name).await?;
    if json_out {
        print_json(&json!({ "name": args.name, "deleted": deleted }))?;
    } else {
        let mode = detect_color_mode();
        if deleted {
            println!(
                "{}",
                success_badge(&format!("Deleted skill '{}'.", args.name), mode)
            );
        } else {
            println!(
                "{}",
                warning_badge(&format!("Skill '{}' did not exist.", args.name), mode)
            );
        }
    }
    Ok(())
}

fn collect_local_skill_files(root: &Path) -> Result<Vec<LocalSkillFile>> {
    let meta = std::fs::symlink_metadata(root).map_err(|err| {
        CliError::InvalidArgument(format!("cannot inspect '{}': {err}", root.display()))
    })?;
    if meta.file_type().is_symlink() {
        return Err(CliError::InvalidArgument(format!(
            "skill path '{}' must not be a symlink",
            root.display()
        )));
    }
    if meta.is_file() {
        let bytes = std::fs::read(root).map_err(|err| {
            CliError::InvalidArgument(format!("cannot read '{}': {err}", root.display()))
        })?;
        let size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if size > MAX_SKILL_TOTAL_BYTES {
            return Err(CliError::InvalidArgument(format!(
                "skill file exceeds maximum size of {MAX_SKILL_TOTAL_BYTES} bytes"
            )));
        }
        return Ok(vec![LocalSkillFile {
            path: SKILL_ENTRY_FILE.to_owned(),
            mime: "text/markdown".to_owned(),
            bytes: Bytes::from(bytes),
            executable: false,
        }]);
    }
    if !meta.is_dir() {
        return Err(CliError::InvalidArgument(format!(
            "skill path '{}' must be a directory or regular file",
            root.display()
        )));
    }

    let mut files = Vec::new();
    let mut total_bytes = 0_u64;
    walk_skill_dir(root, "", &mut files, &mut total_bytes)?;
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

fn walk_skill_dir(
    dir: &Path,
    prefix: &str,
    out: &mut Vec<LocalSkillFile>,
    total_bytes: &mut u64,
) -> Result<()> {
    let entries = std::fs::read_dir(dir).map_err(|err| {
        CliError::InvalidArgument(format!("cannot read directory '{}': {err}", dir.display()))
    })?;
    for entry in entries {
        let entry = entry.map_err(|err| {
            CliError::InvalidArgument(format!(
                "directory walk error in '{}': {err}",
                dir.display()
            ))
        })?;
        let file_name = entry.file_name();
        let Some(name_str) = file_name.to_str() else {
            return Err(CliError::InvalidArgument(format!(
                "non-UTF-8 entry inside skill directory '{}'",
                dir.display()
            )));
        };
        if IGNORED_SKILL_ENTRIES.contains(&name_str) {
            continue;
        }
        let rel = if prefix.is_empty() {
            name_str.to_owned()
        } else {
            format!("{prefix}/{name_str}")
        };
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path).map_err(|err| {
            CliError::InvalidArgument(format!("cannot stat '{}': {err}", path.display()))
        })?;
        if meta.file_type().is_symlink() {
            return Err(CliError::InvalidArgument(format!(
                "skill entry '{rel}' must not be a symlink"
            )));
        }
        if meta.is_dir() {
            walk_skill_dir(&path, &rel, out, total_bytes)?;
            continue;
        }
        if !meta.is_file() {
            return Err(CliError::InvalidArgument(format!(
                "skill entry '{rel}' is not a regular file"
            )));
        }
        if !is_valid_skill_file_path(&rel) {
            return Err(CliError::InvalidArgument(format!(
                "invalid skill file path '{rel}'"
            )));
        }
        if out.len() >= MAX_SKILL_FILES {
            return Err(CliError::InvalidArgument(format!(
                "skill directory exceeds maximum of {MAX_SKILL_FILES} files"
            )));
        }
        let bytes = std::fs::read(&path).map_err(|err| {
            CliError::InvalidArgument(format!("cannot read '{}': {err}", path.display()))
        })?;
        *total_bytes = total_bytes.saturating_add(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
        if *total_bytes > MAX_SKILL_TOTAL_BYTES {
            return Err(CliError::InvalidArgument(format!(
                "skill total size exceeds maximum of {MAX_SKILL_TOTAL_BYTES} bytes"
            )));
        }
        out.push(LocalSkillFile {
            path: rel,
            mime: infer_mime_type(&path).to_owned(),
            bytes: Bytes::from(bytes),
            executable: is_executable(&meta),
        });
    }
    Ok(())
}

fn is_executable(meta: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        (meta.permissions().mode() & 0o111) != 0
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        false
    }
}
