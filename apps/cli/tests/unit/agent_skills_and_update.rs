// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::Parser as _;
use flate2::Compression;
use flate2::write::GzEncoder;
use host::extension::sha256_hex;
use o_machine_cli::cli::agent_skills::{
    AgentSkillTarget, AgentSkillsStamp, AgentSkillsSyncState, BUNDLED_SKILLS,
    check_local_skills_drift, find_bundled_skill, find_bundled_skill_file,
    inspect_agent_skills_status, remove_agent_skills, sync_agent_skills,
};
use o_machine_cli::cli::update::{
    UpdateArgs, UpdateEndpoints, execute_update_with, find_checksum_for_asset,
    is_prerelease_version, parse_release_tags_from_atom, read_update_cache,
};
use o_machine_cli::cli::{Cli, Command};
use o_machine_cli::{ClientLayout, is_update_check_disabled_from};
use serde_json::Value;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

use crate::TestResult;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

fn collect_relative_files(
    root: &Path,
    prefix: &Path,
    out: &mut BTreeMap<String, Vec<u8>>,
) -> TestResult {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        let rel = prefix.join(entry.file_name());
        if path.is_dir() {
            collect_relative_files(&path, &rel, out)?;
        } else if path.is_file() {
            let rel_posix = rel.to_string_lossy().replace('\\', "/");
            out.insert(rel_posix, fs::read(&path)?);
        }
    }
    Ok(())
}

fn parse_frontmatter(raw: &str) -> Option<&str> {
    let rest = raw.strip_prefix("---\n")?;
    let end = rest.find("\n---\n")?;
    Some(&rest[..end])
}

fn extract_markdown_links(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_fence = false;
    for line in raw.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        // Strip inline code spans so example links inside backticks don't false-positive.
        let mut stripped = String::with_capacity(line.len());
        let mut in_code = false;
        for ch in line.chars() {
            if ch == '`' {
                in_code = !in_code;
            } else if !in_code {
                stripped.push(ch);
            }
        }
        let bytes = stripped.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'['
                && let Some(close_bracket) = stripped[i + 1..].find("](")
            {
                let start_url = i + 1 + close_bracket + 2;
                if let Some(close_paren) = stripped[start_url..].find(')') {
                    let target = stripped[start_url..start_url + close_paren].trim();
                    if !target.starts_with("http://")
                        && !target.starts_with("https://")
                        && !target.starts_with("mailto:")
                        && !target.is_empty()
                    {
                        out.push(target.to_owned());
                    }
                    i = start_url + close_paren + 1;
                    continue;
                }
            }
            i += 1;
        }
    }
    out
}

fn contains_placeholder_token(raw: &str) -> Option<&'static str> {
    ["TODO", "FIXME", "TBD"]
        .into_iter()
        .find(|&banned| raw.contains(banned))
}

fn split_shell_words(cmd: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for ch in cmd.chars() {
        match quote {
            Some(q) if ch == q => quote = None,
            None if ch == '\'' || ch == '"' => quote = Some(ch),
            None if ch.is_whitespace() => {
                if !cur.is_empty() {
                    words.push(std::mem::take(&mut cur));
                }
            }
            Some(_) | None => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

fn substitute_placeholder(token: &str) -> String {
    if !token.contains('<') || !token.contains('>') {
        return token.to_owned();
    }
    let mut result = token.to_owned();
    for (pat, rep) in [
        ("<ticket>", "sample-ticket"),
        ("<namespace>", "timeline"),
        ("<ns>", "timeline"),
        ("<alias>", "prod"),
        ("<machine>", "prod"),
        ("<id>", "memory"),
        ("<pkg>", "memory"),
        ("<skill>", "omachine-shared"),
        ("<model>", "deepseek/deepseek-chat"),
        ("<name>", "exa"),
        ("<bot-id>", "bot-01"),
        ("<url>", "https://example.com"),
        ("<https-url>", "https://example.com"),
        ("<path>", "/tmp/sample"),
        ("<file>", "SKILL.md"),
        ("<fqdn>", "om.example.com"),
        ("<tag>", "v0.1.0-alpha.7"),
        ("<KEY>", "api_key"),
        ("<PATH>", "/tmp/secret"),
        ("<VAR>", "OPENROUTER_API_KEY"),
    ] {
        result = result.replace(pat, rep);
    }
    result
}

fn extract_om_commands(raw: &str) -> Vec<String> {
    let mut commands = Vec::new();
    let mut in_sh_fence = false;
    let mut pending_line = String::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            let lang = trimmed.trim_start_matches('`').trim();
            if in_sh_fence {
                if !pending_line.is_empty() {
                    collect_om_segments(&pending_line, &mut commands);
                    pending_line.clear();
                }
                in_sh_fence = false;
            } else if matches!(lang, "sh" | "bash" | "shell") {
                in_sh_fence = true;
            }
            continue;
        }
        if !in_sh_fence {
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(without_slash) = trimmed.strip_suffix('\\') {
            pending_line.push_str(without_slash.trim_end());
            pending_line.push(' ');
        } else {
            pending_line.push_str(trimmed);
            collect_om_segments(&pending_line, &mut commands);
            pending_line.clear();
        }
    }
    commands
}

fn collect_om_segments(line: &str, out: &mut Vec<String>) {
    for segment in line.split('|') {
        let seg = segment.trim();
        if seg.starts_with("om ") {
            out.push(seg.to_owned());
        }
    }
}

fn build_mock_om_tar_gz(om_payload: &[u8]) -> Result<Vec<u8>, std::io::Error> {
    let encoder = GzEncoder::new(Vec::new(), Compression::default());
    let mut builder = tar::Builder::new(encoder);
    let mut header = tar::Header::new_gnu();
    header.set_size(u64::try_from(om_payload.len()).unwrap_or(0));
    header.set_mode(0o755);
    header.set_cksum();
    builder.append_data(&mut header, "om", om_payload)?;
    let encoder = builder.into_inner()?;
    encoder.finish()
}

async fn read_http_head(stream: &mut tokio::net::TcpStream) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0_u8; 1024];
    while buf.len() < 8 * 1024 {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    Ok(buf)
}

async fn spawn_mock_release_server(
    routes: BTreeMap<String, (u16, String, Vec<u8>)>,
) -> Result<(String, tokio::task::JoinHandle<()>), std::io::Error> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let routes = Arc::new(routes);
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let routes_cloned = Arc::clone(&routes);
            tokio::spawn(async move {
                let Ok(req_buf) = read_http_head(&mut stream).await else {
                    return;
                };
                if req_buf.is_empty() {
                    return;
                }
                let req_str = String::from_utf8_lossy(&req_buf);
                let req_path = req_str
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (status, content_type, body) = routes_cloned
                    .get(req_path)
                    .cloned()
                    .unwrap_or_else(|| (404, "text/plain".to_owned(), b"not found".to_vec()));
                let reason = if status == 200 { "OK" } else { "Not Found" };
                let header = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes()).await;
                let _ = stream.write_all(&body).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    Ok((format!("http://{addr}"), handle))
}

#[allow(clippy::too_many_lines)]
#[test]
fn bundled_skills_match_disk_frontmatter_links_and_claude_plugin_manifests() -> TestResult {
    let root = repo_root();
    let skills_root = root.join("skills");
    assert!(skills_root.is_dir(), "skills/ directory must exist");

    // 1. Collect all files under skills/ on disk and compare 1:1 against BUNDLED_SKILLS.
    let mut disk_files = BTreeMap::new();
    collect_relative_files(&skills_root, Path::new(""), &mut disk_files)?;

    let mut embedded_files = BTreeMap::new();
    for skill in BUNDLED_SKILLS {
        for file in skill.files {
            let key = format!("{}/{}", skill.name, file.path);
            embedded_files.insert(key, file.content.as_bytes().to_vec());
        }
    }
    assert_eq!(
        disk_files.keys().collect::<Vec<_>>(),
        embedded_files.keys().collect::<Vec<_>>(),
        "skills/ on disk must match BUNDLED_SKILLS 1:1"
    );
    assert_eq!(disk_files, embedded_files, "embedded bytes must match disk");

    // 2. Validate frontmatter, conciseness, zero placeholders, and relative links.
    for skill in BUNDLED_SKILLS {
        assert!(find_bundled_skill(skill.name).is_some());
        let entry = find_bundled_skill_file(skill, None)
            .ok_or_else(|| format!("missing SKILL.md for {}", skill.name))?;
        let fm = parse_frontmatter(entry.content)
            .ok_or_else(|| format!("{} SKILL.md missing YAML frontmatter", skill.name))?;
        assert!(
            fm.contains(&format!("name: {}", skill.name)),
            "{} frontmatter name mismatch",
            skill.name
        );
        assert!(
            fm.contains("description:"),
            "{} frontmatter missing description",
            skill.name
        );
        assert!(
            fm.contains("version:"),
            "{} frontmatter missing version",
            skill.name
        );
        assert!(
            fm.contains(r#"bins: ["om"]"#),
            "{} frontmatter must require om binary",
            skill.name
        );
        assert!(
            entry.content.lines().count() <= 80,
            "{} SKILL.md should stay concise (<= 80 lines, got {})",
            skill.name,
            entry.content.lines().count()
        );

        for file in skill.files {
            if let Some(banned) = contains_placeholder_token(file.content) {
                return Err(format!(
                    "skills/{}/{} contains banned placeholder '{banned}'",
                    skill.name, file.path
                )
                .into());
            }
            let file_abs = skills_root.join(skill.name).join(file.path);
            let file_dir = file_abs.parent().unwrap_or(&skills_root);
            for link in extract_markdown_links(file.content) {
                let target_file = link.split('#').next().unwrap_or("");
                if target_file.is_empty() {
                    continue;
                }
                let resolved = file_dir.join(target_file);
                assert!(
                    resolved.exists(),
                    "broken relative link '{link}' in skills/{}/{}",
                    skill.name,
                    file.path
                );
            }
        }
    }

    // 3. Validate INSTALL_PROMPT.md exists with zero placeholders.
    let install_prompt = fs::read_to_string(root.join("INSTALL_PROMPT.md"))?;
    assert!(
        contains_placeholder_token(&install_prompt).is_none(),
        "INSTALL_PROMPT.md must not contain placeholder tokens"
    );

    // 4. Validate .claude-plugin/plugin.json & marketplace.json parity with BUNDLED_SKILLS and version.
    let expected_skills: Vec<String> = BUNDLED_SKILLS
        .iter()
        .map(|s| format!("./skills/{}", s.name))
        .collect();
    let expected_version = env!("CARGO_PKG_VERSION");

    let plugin_json: Value = serde_json::from_str(&fs::read_to_string(
        root.join(".claude-plugin/plugin.json"),
    )?)?;
    assert_eq!(plugin_json["version"].as_str(), Some(expected_version));
    let plugin_skills: Vec<String> = plugin_json["skills"]
        .as_array()
        .ok_or("plugin.json missing skills array")?
        .iter()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    assert_eq!(plugin_skills, expected_skills);

    let market_json: Value = serde_json::from_str(&fs::read_to_string(
        root.join(".claude-plugin/marketplace.json"),
    )?)?;
    let first_plugin = market_json["plugins"]
        .as_array()
        .and_then(|arr| arr.first())
        .ok_or("marketplace.json missing plugins[0]")?;
    assert_eq!(first_plugin["version"].as_str(), Some(expected_version));
    let market_skills: Vec<String> = first_plugin["skills"]
        .as_array()
        .ok_or("marketplace.json plugins[0] missing skills array")?
        .iter()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    assert_eq!(market_skills, expected_skills);

    Ok(())
}

#[test]
fn zero_drift_clap_command_gate_over_skills_and_install_prompt() -> TestResult {
    let root = repo_root();
    let mut known_extensions = BTreeSet::new();
    for entry in fs::read_dir(root.join("extensions"))? {
        let entry = entry?;
        if entry.path().is_dir()
            && let Some(name) = entry.file_name().to_str()
        {
            known_extensions.insert(name.to_owned());
        }
    }

    let mut markdown_sources: Vec<(String, String)> = Vec::new();
    for skill in BUNDLED_SKILLS {
        for file in skill.files {
            markdown_sources.push((
                format!("skills/{}/{}", skill.name, file.path),
                file.content.to_owned(),
            ));
        }
    }
    markdown_sources.push((
        "INSTALL_PROMPT.md".to_owned(),
        fs::read_to_string(root.join("INSTALL_PROMPT.md"))?,
    ));

    let mut core_validated = 0usize;
    let mut ext_validated = 0usize;

    for (label, content) in &markdown_sources {
        for raw_cmd in extract_om_commands(content) {
            let words = split_shell_words(&raw_cmd);
            if words.len() < 2 {
                continue;
            }
            // Skip pure meta-templates like `om <extension> --help`.
            if words[1].starts_with('<') || words.iter().any(|w| w == "...") {
                continue;
            }
            // Allow `--help` / `--version` smoke commands.
            if words
                .iter()
                .any(|w| w == "--help" || w == "-h" || w == "--version")
            {
                if !known_extensions.contains(&words[1])
                    && words[1] != "--help"
                    && words[1] != "--version"
                {
                    // Verify the subcommand itself exists on `Cli`.
                    let err = Cli::try_parse_from(&words).err();
                    assert!(
                        err.is_some_and(|e| matches!(
                            e.kind(),
                            clap::error::ErrorKind::DisplayHelp
                                | clap::error::ErrorKind::DisplayVersion
                        )),
                        "invalid help/version example `{raw_cmd}` in {label}"
                    );
                }
                continue;
            }

            let concrete: Vec<String> = words.iter().map(|w| substitute_placeholder(w)).collect();
            let parsed = Cli::try_parse_from(&concrete).map_err(|err| {
                format!(
                    "invalid `om` command `{raw_cmd}` (normalized: `{}`) in {label}: {err}",
                    concrete.join(" ")
                )
            })?;

            match parsed.command {
                Command::External(ext_args) => {
                    let ext_name = ext_args.first().and_then(|s| s.to_str()).unwrap_or("");
                    assert!(
                        known_extensions.contains(ext_name),
                        "unknown command `{raw_cmd}` in {label}: `{ext_name}` is neither a core `om` subcommand nor a real extension under extensions/"
                    );
                    ext_validated += 1;
                }
                _ => {
                    core_validated += 1;
                }
            }
        }
    }

    assert!(
        core_validated >= 40,
        "expected >= 40 validated core `om` examples across skills/ and INSTALL_PROMPT.md, got {core_validated}"
    );
    assert!(
        ext_validated >= 5,
        "expected >= 5 validated extension `om <ext>` examples across skills/, got {ext_validated}"
    );
    Ok(())
}

#[test]
fn agent_skills_sync_status_drift_and_remove_lifecycle() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let cli_dir = tmp.path().join("cli-home");
    let fake_home = tmp.path().join("user-home");
    fs::create_dir_all(fake_home.join(".claude"))?;
    fs::create_dir_all(fake_home.join(".codex"))?;

    let layout = ClientLayout::new(&cli_dir);
    assert!(check_local_skills_drift(&layout).is_none());
    let initial = inspect_agent_skills_status(&layout, Some(&fake_home));
    assert_eq!(initial.status, AgentSkillsSyncState::NotInstalled);
    assert_eq!(initial.detected_targets.len(), 2);

    // First auto sync installs into both detected ~/.claude/skills and ~/.codex/skills.
    let first = sync_agent_skills(
        &layout,
        AgentSkillTarget::Auto,
        &[],
        false,
        Some(&fake_home),
    )?;
    assert_eq!(first.targets.len(), 2);
    let expected_total_files: usize = BUNDLED_SKILLS.iter().map(|s| s.files.len()).sum();
    assert_eq!(first.files_written, expected_total_files * 2);
    assert_eq!(first.files_unchanged, 0);
    assert!(
        fake_home
            .join(".claude/skills/omachine-shared/SKILL.md")
            .is_file()
    );
    assert!(
        fake_home
            .join(".codex/skills/omachine-ops/references/models-and-config.md")
            .is_file()
    );

    let synced = inspect_agent_skills_status(&layout, Some(&fake_home));
    assert_eq!(synced.status, AgentSkillsSyncState::Synced);
    assert!(check_local_skills_drift(&layout).is_none());

    // Idempotent second sync without --force skips unchanged files.
    let second = sync_agent_skills(
        &layout,
        AgentSkillTarget::Auto,
        &[],
        false,
        Some(&fake_home),
    )?;
    assert_eq!(second.files_written, 0);
    assert_eq!(second.files_unchanged, expected_total_files * 2);

    // Simulate older CLI stamp + stale extra markdown file.
    let stale_stamp = AgentSkillsStamp {
        cli_version: "0.0.1".to_owned(),
        synced_at_ms: 1,
        skills: vec!["omachine-shared".to_owned()],
        targets: first.targets.clone(),
    };
    fs::write(
        layout.agent_skills_stamp_path(),
        serde_json::to_vec_pretty(&stale_stamp)?,
    )?;
    let stale_ref = fake_home.join(".claude/skills/omachine-shared/references/obsolete.md");
    fs::write(&stale_ref, "# old file\n")?;

    let outdated = inspect_agent_skills_status(&layout, Some(&fake_home));
    assert_eq!(outdated.status, AgentSkillsSyncState::Outdated);
    let drift = check_local_skills_drift(&layout).ok_or("expected local skill drift")?;
    assert_eq!(drift.stamped_version, "0.0.1");

    // Re-sync clears stale file and restores Synced status.
    let resynced = sync_agent_skills(
        &layout,
        AgentSkillTarget::Auto,
        &[],
        false,
        Some(&fake_home),
    )?;
    assert_eq!(resynced.stale_files_removed, 1);
    assert!(!stale_ref.exists());
    assert_eq!(
        inspect_agent_skills_status(&layout, Some(&fake_home)).status,
        AgentSkillsSyncState::Synced
    );

    // Remove cleans up synced directories and stamp.
    let removed = remove_agent_skills(&layout, AgentSkillTarget::Auto, &[], Some(&fake_home))?;
    assert_eq!(removed.removed_dirs.len(), BUNDLED_SKILLS.len() * 2);
    assert!(!layout.agent_skills_stamp_path().exists());
    assert_eq!(
        inspect_agent_skills_status(&layout, Some(&fake_home)).status,
        AgentSkillsSyncState::NotInstalled
    );

    // Verify OMACHINE_NO_UPDATE_CHECK pure parser.
    assert!(!is_update_check_disabled_from(|_| None));
    assert!(!is_update_check_disabled_from(|_| Some("0".to_owned())));
    assert!(!is_update_check_disabled_from(|_| Some("false".to_owned())));
    assert!(is_update_check_disabled_from(|_| Some("1".to_owned())));
    assert!(is_update_check_disabled_from(|_| Some("true".to_owned())));
    Ok(())
}

#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn update_check_verified_binary_replacement_and_tamper_rejection() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let layout = ClientLayout::new(tmp.path().join("cli-home"));
    let dest_bin = tmp.path().join("bin/om");
    fs::create_dir_all(dest_bin.parent().ok_or("missing parent")?)?;
    fs::write(&dest_bin, b"old-om-binary")?;

    let new_payload = b"#!/bin/sh\necho upgraded-v0.1.0-alpha.99\n";
    let archive_bytes = build_mock_om_tar_gz(new_payload)?;
    let valid_sha = sha256_hex(&archive_bytes);
    let tampered_sha = "0".repeat(64);
    let good_archive_name = "o-machine-core-v0.1.0-alpha.99-linux-x86_64.tar.gz";
    let bad_archive_name = "o-machine-core-v0.1.0-alpha.98-linux-x86_64.tar.gz";

    let mut routes = BTreeMap::new();
    routes.insert(
        "/releases?per_page=10".to_owned(),
        (
            200,
            "application/json".to_owned(),
            serde_json::to_vec(&serde_json::json!([
                { "tag_name": "v0.1.0-alpha.98", "draft": false, "prerelease": true },
                { "tag_name": "v0.1.0-alpha.99", "draft": false, "prerelease": true },
                { "tag_name": "v9.9.9", "draft": true, "prerelease": false }
            ]))?,
        ),
    );
    routes.insert(
        "/releases/latest".to_owned(),
        (
            200,
            "application/json".to_owned(),
            serde_json::to_vec(&serde_json::json!({
                "tag_name": "v0.1.0",
                "draft": false,
                "prerelease": false
            }))?,
        ),
    );
    routes.insert(
        "/download/v0.1.0-alpha.99/SHA256SUMS".to_owned(),
        (
            200,
            "text/plain".to_owned(),
            format!("{valid_sha}  {good_archive_name}\n").into_bytes(),
        ),
    );
    routes.insert(
        format!("/download/v0.1.0-alpha.99/{good_archive_name}"),
        (200, "application/gzip".to_owned(), archive_bytes.clone()),
    );
    routes.insert(
        "/download/v0.1.0-alpha.98/SHA256SUMS".to_owned(),
        (
            200,
            "text/plain".to_owned(),
            format!("{tampered_sha}  {bad_archive_name}\n").into_bytes(),
        ),
    );
    routes.insert(
        format!("/download/v0.1.0-alpha.98/{bad_archive_name}"),
        (200, "application/gzip".to_owned(), archive_bytes),
    );

    let (base_url, server_handle) = spawn_mock_release_server(routes).await?;
    let endpoints = UpdateEndpoints {
        api_base: base_url.clone(),
        download_base: format!("{base_url}/download"),
        allow_insecure_http: false,
    };

    // 1. Pre-release auto-detection picks highest non-draft SemVer (skips draft v9.9.9).
    assert!(is_prerelease_version("0.1.0-alpha.6"));
    assert!(!is_prerelease_version("0.1.0"));
    let check_args = UpdateArgs {
        check: true,
        version: None,
        prerelease: false,
        no_skills: true,
        skills_only: false,
        force: false,
        check_server: false,
    };
    let check_report = execute_update_with(
        &layout,
        &check_args,
        "0.1.0-alpha.6",
        "linux-x86_64",
        &endpoints,
        None,
        false,
    )
    .await?;
    assert_eq!(check_report.channel, "prerelease");
    assert_eq!(check_report.target_version, "0.1.0-alpha.99");
    assert!(check_report.update_available);
    assert!(!check_report.updated);
    let cache = read_update_cache(&layout).ok_or("update-check.json should be cached")?;
    assert_eq!(cache.latest_version, "0.1.0-alpha.99");

    // 2. Stable binary tracks /releases/latest unless --prerelease is passed.
    let stable_check = execute_update_with(
        &layout,
        &check_args,
        "0.0.9",
        "linux-x86_64",
        &endpoints,
        None,
        false,
    )
    .await?;
    assert_eq!(stable_check.channel, "stable");
    assert_eq!(stable_check.target_version, "0.1.0");
    assert!(stable_check.update_available);

    // 3. Verified binary self-update replaces dest_bin atomically after SHA-256 verification.
    let install_args = UpdateArgs {
        check: false,
        version: None,
        prerelease: false,
        no_skills: true,
        skills_only: false,
        force: false,
        check_server: false,
    };
    let install_report = execute_update_with(
        &layout,
        &install_args,
        "0.1.0-alpha.6",
        "linux-x86_64",
        &endpoints,
        Some(&dest_bin),
        false,
    )
    .await?;
    assert!(install_report.updated);
    assert_eq!(
        install_report.verified_sha256.as_deref(),
        Some(valid_sha.as_str())
    );
    assert_eq!(fs::read(&dest_bin)?, new_payload);

    // 4. Tampered SHA-256 fails closed without touching dest_bin.
    let tamper_args = UpdateArgs {
        check: false,
        version: Some("v0.1.0-alpha.98".to_owned()),
        prerelease: true,
        no_skills: true,
        skills_only: false,
        force: true,
        check_server: false,
    };
    let tamper_err = execute_update_with(
        &layout,
        &tamper_args,
        "0.1.0-alpha.6",
        "linux-x86_64",
        &endpoints,
        Some(&dest_bin),
        false,
    )
    .await
    .err()
    .ok_or("tampered SHA-256 must fail closed")?;
    assert!(tamper_err.to_string().contains("SHA-256 checksum mismatch"));
    assert_eq!(fs::read(&dest_bin)?, new_payload);

    // 5. Windows returns actionable manual .zip guidance.
    let win_report = execute_update_with(
        &layout,
        &install_args,
        "0.1.0-alpha.6",
        "windows-x86_64",
        &endpoints,
        Some(&dest_bin),
        false,
    )
    .await?;
    assert!(!win_report.updated);
    let note = win_report
        .manual_note
        .ok_or("expected Windows manual_note")?;
    assert!(note.contains(".zip"));
    assert!(note.contains("SHA256SUMS"));

    // 6. Non-loopback plaintext HTTP is rejected unless explicitly permitted.
    let insecure_endpoints = UpdateEndpoints {
        api_base: "http://example.invalid".to_owned(),
        download_base: "http://example.invalid/download".to_owned(),
        allow_insecure_http: false,
    };
    let insecure_err = execute_update_with(
        &layout,
        &check_args,
        "0.1.0-alpha.6",
        "linux-x86_64",
        &insecure_endpoints,
        None,
        false,
    )
    .await
    .err()
    .ok_or("non-loopback plaintext HTTP must be rejected")?;
    assert!(insecure_err.to_string().contains("non-HTTPS"));

    // Checksum parser handles both GNU (`  `) and BSD (` *`) formats.
    assert_eq!(
        find_checksum_for_asset(
            &format!("{valid_sha} *{good_archive_name}\n"),
            good_archive_name
        )?,
        valid_sha
    );

    // Atom feed parser extracts deduplicated release tags cleanly.
    let sample_atom = r#"
        <entry><link rel="alternate" href="https://github.com/EricSanchezok/o-machine/releases/tag/v0.1.0-alpha.7"/></entry>
        <entry><link rel="alternate" href="https://github.com/EricSanchezok/o-machine/releases/tag/v0.1.0-alpha.6"/></entry>
        <entry><link rel="alternate" href="https://github.com/EricSanchezok/o-machine/releases/tag/v0.1.0-alpha.7"/></entry>
    "#;
    assert_eq!(
        parse_release_tags_from_atom(sample_atom),
        vec!["v0.1.0-alpha.7".to_owned(), "v0.1.0-alpha.6".to_owned()]
    );

    server_handle.abort();
    Ok(())
}
