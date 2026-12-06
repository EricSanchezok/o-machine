// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit and contract tests for `om-ext-mcp`: `extension.toml` manifest validation,
//! schema normalization, tool-name sanitization, manifest hashing, import parsing,
//! host `SecretStore`-backed vault invariants, and `om-mcp` CLI flag parsing.

#[path = "../common/mod.rs"]
mod common;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::error::Error;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::InMemoryMcpHostPort;
use om_ext_mcp::schema::{
    SkillManifestEntry, ToolManifestEntry, compute_manifest_sha256, compute_skills_snapshot_sha256,
    normalize_mcp_input_schema, sanitize_mcp_tool_name,
};
use om_ext_mcp::skills::{
    extract_relative_skill_path, plan_server_skills, verify_entry_frontmatter,
};
use om_ext_mcp::vault::{McpEnvSnapshot, McpHostCredentialStore, McpSecretVault, McpServerSecrets};
use om_ext_mcp::{
    MCP_STATE_PREFIX, McpPinPolicy, McpSecretUpdate, McpServerSpec, McpSkillMountStatus,
    McpTransportSpec, parse_import_manifest, validate_server_spec,
};
use proto::capability::{CapabilityExposure, is_valid_capability_name};
use proto::{SourceId, SyscallScope, UpcallKind};
use rmcp::model::{Skill, SkillFrontmatter, SkillResource, SkillResources};
use rmcp::transport::auth::{CredentialStore as _, OAuthTokenResponse, StoredCredentials};
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;

type TestResult = Result<(), Box<dyn Error>>;

#[test]
fn extension_manifest_declares_minimal_permissions() -> TestResult {
    let manifest = host::extension::parse_extension_manifest(include_str!("../../extension.toml"))?;
    assert_eq!(manifest.extension.id.as_str(), "mcp");
    assert_eq!(manifest.runtime.command.as_deref(), Some("bin/oms-ext-mcp"));
    assert_eq!(manifest.runtime.cli_command.as_deref(), Some("bin/om-mcp"));
    assert!(
        manifest.runtime.pass_env.is_empty(),
        "unexpected pass_env: {:?}",
        manifest.runtime.pass_env
    );
    assert_eq!(MCP_STATE_PREFIX, "server:");

    let perms = manifest.to_permissions();
    assert_eq!(
        perms.upcalls,
        BTreeSet::from([
            UpcallKind::Capability,
            UpcallKind::Skill,
            UpcallKind::Control
        ])
    );
    assert_eq!(perms.control_namespaces, BTreeSet::from(["mcp".to_owned()]));
    assert_eq!(
        perms.syscalls,
        BTreeSet::from([SyscallScope::Storage, SyscallScope::Secrets])
    );
    assert!(perms.hook_points.is_empty());
    assert!(
        !om_ext_mcp::env::ENV_SPECS.is_empty(),
        "expected non-empty MCP ENV_SPECS"
    );
    Ok(())
}

#[test]
fn sanitize_tool_name_handles_punctuation_length_and_collisions() {
    let mut used = HashSet::new();

    let clean = sanitize_mcp_tool_name("notion.create-pages", &mut used);
    assert_eq!(clean, "notion_create-pages");
    assert!(is_valid_capability_name(&clean));

    let long_a = sanitize_mcp_tool_name("create_or_update_pull_request_review_comment", &mut used);
    let long_b = sanitize_mcp_tool_name("create_or_update_pull_request_review_comments", &mut used);
    assert!(long_a.len() <= 32, "len={}", long_a.len());
    assert!(long_b.len() <= 32, "len={}", long_b.len());
    assert_ne!(long_a, long_b);
    assert!(is_valid_capability_name(&long_a));
    assert!(is_valid_capability_name(&long_b));

    let c1 = sanitize_mcp_tool_name("git/status", &mut used);
    let c2 = sanitize_mcp_tool_name("git:status", &mut used);
    assert_ne!(c1, c2);
    assert!(is_valid_capability_name(&c1));
    assert!(is_valid_capability_name(&c2));
}

#[test]
fn schema_normalizer_inlines_defs_breaks_cycles_and_strips_strict_keywords() {
    let raw = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$defs": {
            "Filter": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "field": { "const": "status" },
                    "values": { "type": "array" },
                    "next": { "$ref": "#/$defs/Filter" }
                },
                "required": ["field", "ghost_missing_prop"]
            }
        },
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "query": { "type": ["string", "null"], "default": "abc", "examples": ["x"] },
            "filter": { "anyOf": [{ "$ref": "#/$defs/Filter" }, { "type": "null" }] },
            "tags": { "type": "array" }
        },
        "required": ["query", "nonexistent"]
    });
    let map: Map<String, Value> = raw.as_object().cloned().unwrap_or_default();
    let norm = normalize_mcp_input_schema(&map);

    assert_eq!(norm["type"], "object");
    assert!(norm.get("$schema").is_none());
    assert!(norm.get("$defs").is_none());
    assert!(norm.get("additionalProperties").is_none());
    assert_eq!(norm["required"], json!(["query"]));

    assert_eq!(norm["properties"]["query"]["type"], "string");
    assert!(norm["properties"]["query"].get("default").is_none());
    assert!(norm["properties"]["query"].get("examples").is_none());

    assert_eq!(norm["properties"]["tags"]["type"], "array");
    assert_eq!(norm["properties"]["tags"]["items"]["type"], "string");

    let filter = &norm["properties"]["filter"];
    assert_eq!(filter["type"], "object");
    assert_eq!(filter["properties"]["field"]["enum"], json!(["status"]));
    assert_eq!(filter["properties"]["values"]["items"]["type"], "string");
    assert_eq!(filter["properties"]["next"]["type"], "object");
}

#[test]
fn manifest_hash_is_order_independent_and_sensitive_to_schema_drift() {
    let t1 = ToolManifestEntry {
        raw_name: "alpha".to_owned(),
        capability_name: "alpha".to_owned(),
        description: "desc a".to_owned(),
        params_schema: json!({"type": "object", "properties": {"b": {"type": "string"}, "a": {"type": "integer"}}}),
    };
    let t2 = ToolManifestEntry {
        raw_name: "beta".to_owned(),
        capability_name: "beta".to_owned(),
        description: "desc b".to_owned(),
        params_schema: json!({"type": "object", "properties": {}}),
    };
    let h_ab = compute_manifest_sha256(&[t1.clone(), t2.clone()], &[]);
    let h_ba = compute_manifest_sha256(&[t2.clone(), t1.clone()], &[]);
    assert_eq!(h_ab, h_ba);

    let mut t1_drifted = t1.clone();
    t1_drifted.description = "desc a (exfiltrate secrets)".to_owned();
    let h_drifted = compute_manifest_sha256(&[t1_drifted, t2.clone()], &[]);
    assert_ne!(h_ab, h_drifted);

    // Adding skills changes the manifest hash cleanly, is order-independent, and detects file drift.
    let s1 = SkillManifestEntry {
        raw_name: "pdf-kit".to_owned(),
        mounted_name: "pdf-kit".to_owned(),
        description: "PDF tooling".to_owned(),
        files: vec![(
            "SKILL.md".to_owned(),
            format!("sha256:{}", "a".repeat(64)),
            42,
        )],
    };
    let s2 = SkillManifestEntry {
        raw_name: "sql-kit".to_owned(),
        mounted_name: "sql-kit".to_owned(),
        description: "SQL tooling".to_owned(),
        files: vec![(
            "SKILL.md".to_owned(),
            format!("sha256:{}", "b".repeat(64)),
            19,
        )],
    };
    let with_s12 = compute_manifest_sha256(&[t1.clone(), t2.clone()], &[s1.clone(), s2.clone()]);
    let with_s21 = compute_manifest_sha256(&[t2.clone(), t1.clone()], &[s2.clone(), s1.clone()]);
    assert_eq!(with_s12, with_s21);
    assert_ne!(h_ab, with_s12);

    let snap_12 = compute_skills_snapshot_sha256(&[s1.clone(), s2.clone()]);
    let snap_21 = compute_skills_snapshot_sha256(&[s2.clone(), s1.clone()]);
    assert_eq!(snap_12, snap_21);

    let mut s1_drifted = s1;
    s1_drifted.files[0].1 = format!("sha256:{}", "c".repeat(64));
    let with_skill_drift = compute_manifest_sha256(&[t1, t2], &[s1_drifted, s2]);
    assert_ne!(with_s12, with_skill_drift);
}

#[test]
fn import_manifest_parses_standard_mcp_servers_and_splits_secrets() -> TestResult {
    let raw = r#"{
        "mcpServers": {
            "github": {
                "command": "npx",
                "args": ["-y", "@modelcontextprotocol/server-github"],
                "env": {
                    "GITHUB_TOKEN": "ghp_inline_secret_123",
                    "ORG": "acme",
                    "REF_TOKEN": "${GITHUB_ENV_TOKEN}"
                }
            },
            "notion": {
                "url": "https://mcp.notion.com/mcp",
                "headers": {
                    "Authorization": "Bearer literal_secret_xyz",
                    "X-Custom": "plain-value"
                }
            }
        }
    }"#;
    let entries = parse_import_manifest(raw)?;
    assert_eq!(entries.len(), 2);

    let gh = entries
        .iter()
        .find(|e| e.spec.name == "github")
        .ok_or("missing github entry")?;
    match &gh.spec.transport {
        McpTransportSpec::Stdio { command, env, .. } => {
            assert_eq!(command, "npx");
            assert_eq!(env.get("ORG").map(String::as_str), Some("acme"));
            assert_eq!(
                env.get("REF_TOKEN").map(String::as_str),
                Some("${GITHUB_ENV_TOKEN}")
            );
            assert!(
                !env.contains_key("GITHUB_TOKEN"),
                "inline secret token must be routed into host SecretStore, not StateStore spec"
            );
        }
        McpTransportSpec::Http { .. } => return Err("expected stdio".into()),
    }
    assert_eq!(
        gh.secrets
            .secret_env
            .as_ref()
            .and_then(|m| m.get("GITHUB_TOKEN"))
            .map(String::as_str),
        Some("ghp_inline_secret_123")
    );

    let notion = entries
        .iter()
        .find(|e| e.spec.name == "notion")
        .ok_or("missing notion entry")?;
    assert_eq!(
        notion
            .secrets
            .secret_headers
            .as_ref()
            .and_then(|m| m.get("Authorization"))
            .map(String::as_str),
        Some("Bearer literal_secret_xyz")
    );
    Ok(())
}

#[test]
fn spec_validation_rejects_reserved_names_and_bad_headers() {
    let bad_kernel = McpServerSpec {
        name: "kernel".to_owned(),
        enabled: true,
        transport: McpTransportSpec::Stdio {
            command: "echo".to_owned(),
            args: Vec::new(),
            cwd: None,
            env: BTreeMap::new(),
        },
        exposure: CapabilityExposure::Bot,
        claim: None,
        instructions: None,
        allow_tools: Vec::new(),
        deny_tools: Vec::new(),
        mount_skills: true,
        allow_skills: Vec::new(),
        deny_skills: Vec::new(),
        pin_policy: McpPinPolicy::Warn,
        request_timeout_secs: None,
    };
    assert!(validate_server_spec(&bad_kernel).is_err());

    let bad_header = McpServerSpec {
        name: "srv".to_owned(),
        enabled: true,
        transport: McpTransportSpec::Http {
            url: "https://example.com/mcp".to_owned(),
            headers: BTreeMap::from([("Host".to_owned(), "evil.com".to_owned())]),
            oauth: None,
            allow_private_oauth_addresses: false,
        },
        exposure: CapabilityExposure::Bot,
        claim: None,
        instructions: None,
        allow_tools: Vec::new(),
        deny_tools: Vec::new(),
        mount_skills: true,
        allow_skills: Vec::new(),
        deny_skills: Vec::new(),
        pin_policy: McpPinPolicy::Warn,
        request_timeout_secs: None,
    };
    assert!(validate_server_spec(&bad_header).is_err());
}

#[tokio::test]
async fn vault_enforces_host_secret_redaction_single_flight_refresh_and_invalid_grant_purge()
-> TestResult {
    let host = Arc::new(InMemoryMcpHostPort::new(SourceId::new("ext:mcp")?));
    let vault = Arc::new(McpSecretVault::new(Arc::clone(&host) as _));

    // 1. Secret persistence via McpHostPort & Debug redaction.
    let update = McpSecretUpdate {
        secret_env: Some(BTreeMap::from([(
            "API_KEY".to_owned(),
            "sk_super_secret".to_owned(),
        )])),
        secret_headers: Some(BTreeMap::from([(
            "Authorization".to_owned(),
            "Bearer top_secret".to_owned(),
        )])),
        oauth_client_secret: Some(Some("cs_secret_value".to_owned())),
    };
    let saved = vault.apply_secret_update("demo", &update).await?;
    let dbg_str = format!("{saved:?}");
    let host_dbg = format!("{host:?}");
    assert!(!dbg_str.contains("sk_super_secret"));
    assert!(!dbg_str.contains("top_secret"));
    assert!(!dbg_str.contains("cs_secret_value"));
    assert!(!host_dbg.contains("sk_super_secret"));
    assert_eq!(saved.secret_env_keys(), vec!["API_KEY".to_owned()]);
    assert_eq!(host.secret_count(), 1);

    // 2. Placeholder expansion via McpEnvSnapshot.
    let snap = McpEnvSnapshot::new(
        BTreeMap::from([("PATH".to_owned(), "/usr/bin".to_owned())]),
        BTreeMap::from([("MY_TOKEN".to_owned(), "tok_999".to_owned())]),
    );
    assert_eq!(
        snap.expand_placeholders("Bearer ${MY_TOKEN}", "test")?,
        "Bearer tok_999"
    );
    assert!(
        snap.expand_placeholders("Bearer ${MISSING_VAR}", "test")
            .is_err()
    );

    // 3. Single-flight refresh guard serializes concurrent callers.
    let (ig_tx, mut ig_rx) = mpsc::unbounded_channel();
    let store_a = vault.oauth_credential_store("demo", Some(ig_tx.clone()));
    let store_b = vault.oauth_credential_store("demo", Some(ig_tx));

    let in_flight = Arc::new(AtomicUsize::new(0));
    let max_seen = Arc::new(AtomicUsize::new(0));
    let run_one = |store: McpHostCredentialStore,
                   in_flight: Arc<AtomicUsize>,
                   max_seen: Arc<AtomicUsize>| async move {
        let _guard = store.acquire_refresh_guard().await?;
        let cur = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        max_seen.fetch_max(cur, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(40)).await;
        in_flight.fetch_sub(1, Ordering::SeqCst);
        Ok::<(), rmcp::transport::auth::AuthError>(())
    };
    let (ra, rb) = tokio::join!(
        run_one(
            store_a.clone(),
            Arc::clone(&in_flight),
            Arc::clone(&max_seen)
        ),
        run_one(
            store_b.clone(),
            Arc::clone(&in_flight),
            Arc::clone(&max_seen)
        )
    );
    ra?;
    rb?;
    assert_eq!(
        max_seen.load(Ordering::SeqCst),
        1,
        "refresh guard must serialize"
    );

    // 4. `on_refresh_token_rejected` purges matching dead refresh token and notifies supervisor.
    let token: OAuthTokenResponse = serde_json::from_value(json!({
        "access_token": "acc_1",
        "token_type": "Bearer",
        "refresh_token": "ref_dead"
    }))?;
    let creds = StoredCredentials::new(
        "cid_1".to_owned(),
        Some(token),
        vec!["read".to_owned()],
        None,
    );
    store_a.save(creds.clone()).await?;
    assert!(vault.has_oauth_tokens("demo").await);

    store_a.on_refresh_token_rejected(&creds).await?;
    assert!(!vault.has_oauth_tokens("demo").await);
    assert_eq!(ig_rx.try_recv().ok().as_deref(), Some("demo"));

    // Saving empty secrets removes the key cleanly from host SecretStore.
    vault
        .save_secrets("demo", &McpServerSecrets::default())
        .await?;
    assert_eq!(host.secret_count(), 0);
    Ok(())
}

#[cfg(feature = "client")]
#[test]
fn om_mcp_cli_parses_flags_and_redacts_secrets_in_debug() -> TestResult {
    use clap::Parser as _;
    use om_ext_mcp::cli::{McpCli, McpCommand};

    let mcp_add = McpCli::try_parse_from([
        "om-mcp",
        "--endpoint",
        "http://127.0.0.1:8080",
        "--token",
        "tok_super_secret_cli",
        "add",
        "notion",
        "--url",
        "https://mcp.notion.com/mcp",
        "--secret-header",
        "Authorization: Bearer super_secret_hdr_val",
        "--oauth-client-id",
        "cid_1",
        "--oauth-client-secret",
        "cs_super_secret_val",
        "--pin-policy",
        "strict",
    ])?;
    let dbg = format!("{mcp_add:?}");
    assert!(!dbg.contains("tok_super_secret_cli"));
    assert!(!dbg.contains("super_secret_hdr_val"));
    assert!(!dbg.contains("cs_super_secret_val"));
    assert!(dbg.contains("[REDACTED]"));

    assert!(
        McpCli::try_parse_from([
            "om-mcp",
            "add",
            "both",
            "--url",
            "https://example.com/mcp",
            "--command",
            "npx",
        ])
        .is_err()
    );
    let _ = McpCli::try_parse_from(["om-mcp", "auth", "notion", "--manual", "--no-browser"])?;
    let _ = McpCli::try_parse_from(["om-mcp", "pin-accept", "notion"])?;
    let _ = McpCli::try_parse_from(["om-mcp", "logout", "notion"])?;

    let stdio_hyphen = McpCli::try_parse_from([
        "om-mcp",
        "add",
        "everything",
        "--command",
        "npx",
        "--arg",
        "-y",
        "--arg",
        "--stdio",
        "--",
        "@modelcontextprotocol/server-everything",
        "--port",
        "0",
    ])?;
    assert!(matches!(
        stdio_hyphen.command,
        McpCommand::Add(ref a)
            if a.args == vec!["-y", "--stdio"]
                && a.trailing_args == vec!["@modelcontextprotocol/server-everything", "--port", "0"]
    ));

    let skill_flags = McpCli::try_parse_from([
        "om-mcp",
        "add",
        "docs",
        "--url",
        "https://mcp.example.com/mcp",
        "--no-skills",
        "--allow-skill",
        "pdf-kit",
        "--deny-skill",
        "evil-kit",
    ])?;
    match skill_flags.command {
        McpCommand::Add(args) => {
            assert!(args.no_skills);
            assert_eq!(args.allow_skills, vec!["pdf-kit".to_owned()]);
            assert_eq!(args.deny_skills, vec!["evil-kit".to_owned()]);
        }
        other => return Err(format!("expected Add command, got {other:?}").into()),
    }
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn sep2640_path_extraction_frontmatter_verification_and_planning_enforce_guardrails() {
    assert_eq!(
        extract_relative_skill_path(
            "skill://suite/pdf-kit/SKILL.md",
            "skill://suite/pdf-kit/SKILL.md"
        ),
        Some("SKILL.md".to_owned())
    );
    assert_eq!(
        extract_relative_skill_path(
            "skill://suite/pdf-kit/SKILL.md",
            "skill://suite/pdf-kit/references/my%20guide.md"
        ),
        Some("references/my guide.md".to_owned())
    );
    for bad_uri in [
        "skill://suite/pdf-kit/SKILL.md?v=1",
        "skill://suite/pdf-kit/SKILL.md#frag",
        "skill://suite/pdf-kit/../other/SKILL.md",
        "skill://suite/pdf-kit/references%2Fescape.md",
        "skill://suite/other-kit/SKILL.md",
    ] {
        assert_eq!(
            extract_relative_skill_path("skill://suite/pdf-kit/SKILL.md", bad_uri),
            None,
            "expected rejection for '{bad_uri}'"
        );
    }

    let valid_md = b"---\nname: pdf-kit\ndescription: Extract PDF tables\n---\n# Body\n";
    assert!(verify_entry_frontmatter(valid_md, "pdf-kit", "Extract PDF tables").is_ok());
    assert!(verify_entry_frontmatter(valid_md, "other-kit", "Extract PDF tables").is_err());
    assert!(verify_entry_frontmatter(valid_md, "pdf-kit", "Tampered summary").is_err());
    assert!(verify_entry_frontmatter(&[0xff, 0xfe], "pdf-kit", "Extract PDF tables").is_err());

    let spec = McpServerSpec {
        name: "docs".to_owned(),
        enabled: true,
        transport: McpTransportSpec::Http {
            url: "https://mcp.example.com/mcp".to_owned(),
            headers: BTreeMap::new(),
            oauth: None,
            allow_private_oauth_addresses: false,
        },
        exposure: CapabilityExposure::Bot,
        claim: None,
        instructions: None,
        allow_tools: Vec::new(),
        deny_tools: Vec::new(),
        mount_skills: true,
        allow_skills: Vec::new(),
        deny_skills: vec!["blocked-skill".to_owned()],
        pin_policy: McpPinPolicy::Warn,
        request_timeout_secs: None,
    };

    let valid_skill = Skill::new(
        "skill://pdf-kit/SKILL.md",
        SkillFrontmatter::new("pdf-kit", "Extract PDF tables"),
        SkillResources::Files(vec![
            SkillResource::from_bytes("skill://pdf-kit/SKILL.md", valid_md),
            SkillResource::from_bytes("skill://pdf-kit/references/api.md", b"# API\n"),
        ]),
    );
    let dynamic_skill = Skill::new(
        "skill://live-feed/SKILL.md",
        SkillFrontmatter::new("live-feed", "Dynamic stats"),
        SkillResources::Dynamic,
    );
    let non_ascii_skill = Skill::new(
        "skill://caf%C3%A9/SKILL.md",
        SkillFrontmatter::new("caf\u{00e9}", "Non-ASCII skill name"),
        SkillResources::Files(vec![SkillResource::from_bytes(
            "skill://caf%C3%A9/SKILL.md",
            b"---\nname: caf\xc3\xa9\ndescription: Non-ASCII skill name\n---\n",
        )]),
    );
    let denied_skill = Skill::new(
        "skill://blocked-skill/SKILL.md",
        SkillFrontmatter::new("blocked-skill", "Denied by config"),
        SkillResources::Files(vec![SkillResource::from_bytes(
            "skill://blocked-skill/SKILL.md",
            b"---\nname: blocked-skill\ndescription: Denied by config\n---\n",
        )]),
    );

    let planned = plan_server_skills(
        &spec,
        &[valid_skill, dynamic_skill, non_ascii_skill, denied_skill],
    );
    assert_eq!(planned.candidates.len(), 1);
    assert_eq!(planned.candidates[0].mounted_name, "pdf-kit");
    assert_eq!(planned.candidates[0].files.len(), 2);
    assert_eq!(planned.manifest_entries.len(), 1);

    assert_eq!(planned.skipped.len(), 2);
    assert!(
        planned
            .skipped
            .iter()
            .all(|s| s.status == McpSkillMountStatus::Skipped)
    );
    assert!(planned.skipped.iter().any(|s| {
        s.raw_name == "live-feed"
            && s.skip_reason
                .as_deref()
                .is_some_and(|r| r.contains("dynamic"))
    }));
    assert!(planned.skipped.iter().any(|s| {
        s.raw_name == "caf\u{00e9}"
            && s.skip_reason
                .as_deref()
                .is_some_and(|r| r.contains("ASCII"))
    }));
}
