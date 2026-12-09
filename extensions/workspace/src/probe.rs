// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Lightweight, read-only workspace and `PATH` environment probe.
//!
//! Runs once per `Ready` logical workspace at boot or hot-upsert (`< 2ms`, zero subprocess
//! spawns) to populate per-project metadata surfaced via `<workspace_context>` `BeforeInfer`
//! hooks and `<ns>.status` / `<ns>.workspace.list` Control Plane RPCs without invalidating static
//! `Zone 0` / `Zone B0` prompt KV caches.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::env::split_path_list;
use crate::platform::active_shell;

const GUIDANCE_CANDIDATES: &[&str] = &["AGENTS.md", "CLAUDE.md", "README.md"];

const MANIFEST_CANDIDATES: &[&str] = &[
    "Cargo.toml",
    "package.json",
    "pyproject.toml",
    "requirements.txt",
    "go.mod",
    "Makefile",
    "CMakeLists.txt",
    "Dockerfile",
];

/// Curated CLI slots probed against `child_env["PATH"]`.
///
/// Each slot tests names in priority order and records the first exact executable name found
/// (for example `"fd"`, falling back to Debian's `"fdfind"` only when `"fd"` is absent).
const CURATED_TOOL_SLOTS: &[&[&str]] = &[
    &["rg"],
    &["fd", "fdfind"],
    &["ast-grep"],
    &["git"],
    &["gh"],
    &["jq"],
    &["sqlite3"],
    &["python3"],
    &["uv"],
    &["uvx"],
    &["node"],
    &["npm"],
    &["npx"],
    &["cargo"],
    &["go"],
    &["make"],
    &["curl"],
    &["ssh"],
    &["tmux"],
    &["ps"],
    &["ss"],
];

/// Static read-only startup snapshot of a mounted workspace and its available CLI environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceProbe {
    /// Basename of the mounted workspace root (e.g. `"o-machine"`, `"workspace"`).
    pub root_name: String,
    /// Active host shell executable invoked by `exec` (e.g. `"/bin/bash"`, `"/bin/sh"`, `"powershell.exe"`).
    pub shell: &'static str,
    /// Whether `.git` (directory or worktree/submodule pointer file) exists at the workspace root.
    pub is_git_repo: bool,
    /// Project guidance files present at the workspace root.
    pub guidance_files: Vec<&'static str>,
    /// Recognized build/package manifests present at the workspace root.
    pub manifests: Vec<&'static str>,
    /// Curated CLI commands detected as executable on `child_env["PATH"]`.
    pub available_tools: Vec<&'static str>,
}

impl WorkspaceProbe {
    /// Derives compact lowercase project tags (e.g. `["git", "rust"]`) for concise `Zone 0B` claims.
    #[must_use]
    pub fn project_tags(&self) -> Vec<&'static str> {
        let mut tags = Vec::new();
        if self.is_git_repo {
            tags.push("git");
        }
        for manifest in &self.manifests {
            let tag = match *manifest {
                "Cargo.toml" => Some("rust"),
                "package.json" => Some("node"),
                "pyproject.toml" | "requirements.txt" => Some("python"),
                "go.mod" => Some("go"),
                "CMakeLists.txt" => Some("c/c++"),
                _ => None,
            };
            if let Some(tag) = tag
                && !tags.contains(&tag)
            {
                tags.push(tag);
            }
        }
        tags
    }

    /// Returns agent-specific root instruction files (`AGENTS.md`, `CLAUDE.md`) present in this mount.
    #[must_use]
    pub fn agent_guidance_files(&self) -> Vec<&'static str> {
        self.guidance_files
            .iter()
            .copied()
            .filter(|name| *name == "AGENTS.md" || *name == "CLAUDE.md")
            .collect()
    }
}

/// Probes `workspace_root` and `child_env["PATH"]` once at mount initialization using pure
/// filesystem metadata lookups (never spawning external binaries).
#[must_use]
pub fn probe_workspace(
    workspace_root: &Path,
    child_env: &BTreeMap<String, String>,
) -> WorkspaceProbe {
    let root_name = workspace_root
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("workspace")
        .to_owned();

    let is_git_repo = workspace_root.join(".git").exists();
    let guidance_files = GUIDANCE_CANDIDATES
        .iter()
        .copied()
        .filter(|name| workspace_root.join(name).is_file())
        .collect();
    let manifests = MANIFEST_CANDIDATES
        .iter()
        .copied()
        .filter(|name| workspace_root.join(name).is_file())
        .collect();

    let path_dirs: Vec<PathBuf> = child_env
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("PATH"))
        .map_or_default(|(_, v)| split_path_list(v));
    let available_tools = detect_available_tools(&path_dirs);

    WorkspaceProbe {
        root_name,
        shell: active_shell(),
        is_git_repo,
        guidance_files,
        manifests,
        available_tools,
    }
}

fn detect_available_tools(path_dirs: &[PathBuf]) -> Vec<&'static str> {
    if path_dirs.is_empty() {
        return Vec::new();
    }
    let mut found = Vec::new();
    for slot in CURATED_TOOL_SLOTS {
        if let Some(&cmd) = slot
            .iter()
            .find(|&&name| is_command_executable(name, path_dirs))
        {
            found.push(cmd);
        }
    }
    found
}

fn is_command_executable(name: &str, path_dirs: &[PathBuf]) -> bool {
    path_dirs.iter().any(|dir| {
        if dir.as_os_str().is_empty() {
            return false;
        }
        is_executable_in_dir(dir, name)
    })
}

#[cfg(unix)]
fn is_executable_in_dir(dir: &Path, name: &str) -> bool {
    use std::os::unix::fs::PermissionsExt as _;

    let candidate = dir.join(name);
    std::fs::metadata(candidate)
        .is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111 != 0))
}

#[cfg(windows)]
fn is_executable_in_dir(dir: &Path, name: &str) -> bool {
    let direct = dir.join(name);
    if direct.is_file() {
        return true;
    }
    ["exe", "cmd", "bat"]
        .iter()
        .any(|ext| dir.join(format!("{name}.{ext}")).is_file())
}
