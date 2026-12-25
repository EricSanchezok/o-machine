// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit and contract tests for `om-ext-mcp`: `extension.toml` manifest validation,
//! schema normalization, tool-name sanitization, manifest hashing, import parsing,
//! host `SecretStore`-backed vault invariants, and `om-mcp` CLI flag parsing.

mod cli_polish;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::error::Error;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use om_ext_mcp::schema::{
    SkillManifestEntry, ToolManifestEntry, compute_manifest_sha256, compute_skills_snapshot_sha256,
    normalize_mcp_input_schema, sanitize_mcp_tool_name,
};
use om_ext_mcp::skills::{
    extract_relative_skill_path, plan_server_skills, verify_entry_frontmatter,
};
use om_ext_mcp::vault::{McpEnvSnapshot, McpSecretVault, McpServerSecrets};
use om_ext_mcp::{
    McpError, McpExportEntry, McpExportFormat, McpOAuthPatch, McpPinPolicy, McpRuntimeConfig,
    McpSecretUpdate, McpServerPatchRequest, McpServerSpec, McpSkillMountStatus, McpTransportPatch,
    McpTransportSpec, PatchValue, SecretVaultStore, apply_server_patch, parse_import_manifest,
    render_export_manifest, validate_server_spec,
};
use proto::capability::{AgentExposure, is_valid_capability_name};
use proto::{ConfigReloadMode, ExtensionConfigSnapshot, SyscallScope, UpcallKind};
use rmcp::model::{Skill, SkillFrontmatter, SkillResource, SkillResources};
use rmcp::transport::auth::{CredentialStore as _, OAuthTokenResponse, StoredCredentials};
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;

type TestResult = Result<(), Box<dyn Error>>;

#[derive(Default)]
struct InMemorySecretVaultStore {
    secrets: RwLock<HashMap<String, String>>,
}

impl InMemorySecretVaultStore {
    fn secret_count(&self) -> usize {
        self.secrets
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }
}

#[async_trait]
impl SecretVaultStore for InMemorySecretVaultStore {
    async fn secret_get(&self, key: &str) -> om_ext_mcp::Result<Option<String>> {
        Ok(self
            .secrets
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(key)
            .cloned())
    }

    async fn secret_set(&self, key: &str, value: String) -> om_ext_mcp::Result<()> {
        self.secrets
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key.to_owned(), value);
        Ok(())
    }

    async fn secret_delete(&self, key: &str) -> om_ext_mcp::Result<bool> {
        Ok(self
            .secrets
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(key)
            .is_some())
    }
}

#[test]
fn extension_manifest_declares_minimal_permissions() -> TestResult {
    let manifest = host::extension::parse_extension_manifest(include_str!("../../extension.toml"))?;
    let ext_id = manifest.default_extension_id()?;
    assert_eq!(manifest.extension.package.as_str(), "omachine/mcp");
    assert_eq!(ext_id.as_str(), "mcp");
    assert_eq!(manifest.runtime.command.as_deref(), Some("bin/oms-ext-mcp"));
    assert_eq!(manifest.runtime.cli_command.as_deref(), Some("bin/om-mcp"));
    assert!(
        manifest.runtime.pass_env.is_empty(),
        "unexpected pass_env: {:?}",
        manifest.runtime.pass_env
    );

    let perms = manifest.bind_permissions(&ext_id)?;
    assert_eq!(
        perms.upcalls,
        BTreeSet::from([
            UpcallKind::Capability,
            UpcallKind::Skill,
            UpcallKind::Control
        ])
    );
    assert_eq!(perms.control_provide, BTreeSet::from(["mcp".to_owned()]));
    assert_eq!(perms.signal_emit, BTreeSet::from(["mcp".to_owned()]));
    assert_eq!(
        perms.syscalls,
        BTreeSet::from([SyscallScope::Storage, SyscallScope::Secrets])
    );
    assert_eq!(perms.hook_points.len(), 0);

    let cfg = &manifest.config;
    assert_eq!(cfg.schema_version, 1);
    assert_eq!(cfg.reload, ConfigReloadMode::Hot);
    assert_eq!(cfg.test_action.as_deref(), Some("$self.test_config"));
    assert_eq!(
        cfg.resolve_test_action(&ext_id)?.as_deref(),
        Some("mcp.test_config")
    );
    let keys: BTreeSet<&str> = cfg.fields.iter().map(|f| f.key.as_str()).collect();
    assert_eq!(
        keys,
        BTreeSet::from([
            "default_pin_policy",
            "default_mount_skills",
            "default_request_timeout_secs",
            "handshake_timeout_secs",
            "circuit_breaker_threshold",
            "max_stderr_lines",
        ])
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
#[allow(clippy::too_many_lines)]
fn schema_normalizer_is_lossless_across_unions_refs_maps_tuples_and_untyped_values() -> TestResult {
    // 1. Real-world Notion `notion-create-pages` + `notion-move-pages` + `$defs` + dynamic maps +
    //    nullable fields + multi-type arrays + non-string enum/const + tuples + untyped values.
    let raw = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://example.invalid/notion-create-pages.json",
        "$defs": {
            "Filter": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "field": { "const": "status" },
                    "flag": { "const": true },
                    "rank": { "const": 2 },
                    "values": { "type": "array" },
                    "next": { "$ref": "#/$defs/Filter", "description": "Recursive child filter" }
                },
                "required": ["field"]
            },
            "Nested": {
                "$defs": {
                    "Deep Leaf": { "type": "integer", "minimum": 1 }
                }
            }
        },
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "parent": {
                "description": "Target parent destination",
                "anyOf": [
                    { "const": "memory" },
                    {
                        "type": "object",
                        "properties": {
                            "type": { "const": "page_id" },
                            "page_id": { "type": "string" }
                        },
                        "required": ["page_id"],
                        "additionalProperties": false
                    },
                    {
                        "type": "object",
                        "properties": {
                            "type": { "const": "database_id" },
                            "database_id": { "type": "string" }
                        },
                        "required": ["database_id"],
                        "additionalProperties": false
                    },
                    {
                        "type": "object",
                        "properties": {
                            "type": { "const": "data_source_id" },
                            "data_source_id": { "type": "string" }
                        },
                        "required": ["data_source_id"],
                        "additionalProperties": false
                    }
                ]
            },
            "properties_map": {
                "type": "object",
                "additionalProperties": {
                    "anyOf": [
                        { "type": "string" },
                        { "type": "number" },
                        { "type": "boolean" },
                        { "type": "null" }
                    ]
                }
            },
            "query": { "type": ["string", "number", "null"], "default": "abc", "examples": ["x"] },
            "filter": { "anyOf": [{ "$ref": "#/$defs/Filter" }, { "type": "null" }] },
            "wrapped_ref": {
                "allOf": [{ "$ref": "#/$defs/Nested/$defs/Deep%20Leaf" }],
                "description": "Wrapped Pydantic-style ref"
            },
            "multi_all_of": {
                "allOf": [
                    { "type": "object", "properties": { "a": { "type": "string" } }, "required": ["a"] },
                    { "type": "object", "properties": { "b": { "type": "integer" } }, "required": ["b"] }
                ]
            },
            "at_least_one": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "slug": { "type": "string" }
                },
                "anyOf": [
                    { "required": ["id"] },
                    { "required": ["slug"] }
                ]
            },
            "mixed_enum": { "enum": ["asc", "desc", 0, null] },
            "any_payload": { "description": "Arbitrary JSON value" },
            "tags": { "type": "array" },
            "pair_2020": {
                "type": "array",
                "prefixItems": [{ "type": "string" }, { "type": "integer" }]
            },
            "pair_draft7": {
                "type": "array",
                "items": [{ "type": "string" }, { "type": "boolean" }],
                "additionalItems": false
            },
            "draft04_positive": {
                "type": "number",
                "minimum": 0,
                "exclusiveMinimum": true
            },
            "ref_with_validation_sibling": {
                "$ref": "#/$defs/Nested/$defs/Deep%20Leaf",
                "maximum": 10,
                "description": "Bounded leaf"
            }
        },
        "required": ["parent", "nonexistent_ghost"]
    });
    let map: Map<String, Value> = raw.as_object().cloned().unwrap_or_default();
    let norm = normalize_mcp_input_schema(&map);

    // Pure meta-keywords stripped; validation keywords & annotations preserved.
    assert_eq!(norm["type"], "object");
    assert!(norm.get("$schema").is_none());
    assert!(norm.get("$id").is_none());
    assert!(norm.get("$defs").is_none());
    assert_eq!(norm["additionalProperties"], false);
    // Impossible ghost key on closed root object pruned; real required key preserved.
    assert_eq!(norm["required"], json!(["parent"]));

    // All 4 Notion `parent` union branches preserved with lossless const -> enum.
    let parent_branches = norm["properties"]["parent"]["anyOf"]
        .as_array()
        .ok_or("parent.anyOf must be preserved")?;
    assert_eq!(parent_branches.len(), 4);
    assert_eq!(
        parent_branches[0],
        json!({ "type": "string", "enum": ["memory"] })
    );
    assert_eq!(
        parent_branches[3]["properties"]["type"],
        json!({ "type": "string", "enum": ["data_source_id"] })
    );
    assert_eq!(parent_branches[3]["additionalProperties"], false);

    // Dynamic map `additionalProperties` sub-schema preserved intact.
    assert_eq!(
        norm["properties"]["properties_map"]["additionalProperties"]["anyOf"]
            .as_array()
            .map(Vec::len),
        Some(4)
    );

    // Multi-type nullable array + annotations preserved verbatim.
    assert_eq!(
        norm["properties"]["query"]["type"],
        json!(["string", "number", "null"])
    );
    assert_eq!(norm["properties"]["query"]["default"], "abc");
    assert_eq!(norm["properties"]["query"]["examples"], json!(["x"]));

    // Nullable union preserves both resolved `$ref` branch and `null` branch; cycles degrade to `{}`.
    let filter_branches = norm["properties"]["filter"]["anyOf"]
        .as_array()
        .ok_or("filter.anyOf must preserve both branches")?;
    assert_eq!(filter_branches.len(), 2);
    assert_eq!(
        filter_branches[0]["properties"]["field"],
        json!({ "type": "string", "enum": ["status"] })
    );
    assert_eq!(
        filter_branches[0]["properties"]["flag"],
        json!({ "type": "boolean", "enum": [true] })
    );
    assert_eq!(
        filter_branches[0]["properties"]["rank"],
        json!({ "type": "integer", "enum": [2] })
    );
    // Untyped array does NOT fabricate `items: {type: "string"}`.
    assert!(
        filter_branches[0]["properties"]["values"]
            .get("items")
            .is_none()
    );
    // Cyclic `$ref` degrades to permissive `{}` + sibling description (NOT `{type: "object"}`).
    assert_eq!(
        filter_branches[0]["properties"]["next"],
        json!({ "description": "Recursive child filter" })
    );
    assert_eq!(filter_branches[1], json!({ "type": "null" }));

    // Single-element `allOf` wrapper around percent-encoded nested JSON Pointer unwraps cleanly.
    assert_eq!(
        norm["properties"]["wrapped_ref"],
        json!({ "type": "integer", "minimum": 1, "description": "Wrapped Pydantic-style ref" })
    );
    // Multi-branch `allOf`, sibling `properties` + `anyOf`, mixed `enum`, untyped `{}`, and tuples
    // are all preserved without truncation or fabrication.
    assert_eq!(
        norm["properties"]["multi_all_of"]["allOf"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
    assert!(norm["properties"]["at_least_one"]["properties"].is_object());
    assert_eq!(
        norm["properties"]["at_least_one"]["anyOf"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
    assert_eq!(
        norm["properties"]["mixed_enum"]["enum"],
        json!(["asc", "desc", 0, null])
    );
    assert!(norm["properties"]["any_payload"].get("type").is_none());
    assert!(norm["properties"]["tags"].get("items").is_none());
    assert_eq!(
        norm["properties"]["pair_2020"]["prefixItems"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
    assert_eq!(
        norm["properties"]["pair_draft7"]["prefixItems"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
    assert_eq!(norm["properties"]["pair_draft7"]["items"], false);
    assert!(
        norm["properties"]["pair_draft7"]
            .get("additionalItems")
            .is_none()
    );
    assert_eq!(
        norm["properties"]["draft04_positive"],
        json!({ "type": "number", "exclusiveMinimum": 0 })
    );
    assert_eq!(
        norm["properties"]["ref_with_validation_sibling"]["allOf"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );

    // End-to-end `jsonschema` validation proof: every valid Notion / union / dynamic-map / null /
    // untyped / tuple argument passes, while invalid variants still fail cleanly!
    let validator = jsonschema::options().build(&norm)?;
    assert!(validator.is_valid(&json!({ "parent": "memory" })));
    assert!(validator.is_valid(&json!({
        "parent": { "type": "data_source_id", "data_source_id": "d383ed08-1234" },
        "properties_map": { "Title": "Fix MCP", "Score": 100, "Done": true, "Cleared": null },
        "query": 42,
        "filter": null,
        "wrapped_ref": 5,
        "multi_all_of": { "a": "ok", "b": 7 },
        "at_least_one": { "slug": "my-page" },
        "mixed_enum": 0,
        "any_payload": { "nested": [1, true, "x"] },
        "tags": [1, { "k": "v" }],
        "pair_2020": ["label", 9],
        "pair_draft7": ["flag", true],
        "draft04_positive": 0.5,
        "ref_with_validation_sibling": 8
    })));
    assert!(!validator.is_valid(&json!({
        "parent": "memory",
        "pair_draft7": ["flag", true, "extra-rejected-by-items-false"]
    })));
    assert!(!validator.is_valid(&json!({
        "parent": "memory",
        "draft04_positive": 0
    })));
    assert!(validator.is_valid(&json!({
        "parent": { "type": "page_id", "page_id": "p-1" },
        "query": null,
        "filter": { "field": "status", "flag": true, "rank": 2, "values": [1, 2], "next": "any-cycle-leaf" }
    })));
    assert!(validator.is_valid(&json!({
        "parent": { "type": "database_id", "database_id": "db-1" }
    })));
    assert!(!validator.is_valid(&json!({
        "parent": { "type": "bogus", "page_id": "p-1" }
    })));
    assert!(!validator.is_valid(&json!({
        "parent": "memory",
        "ref_with_validation_sibling": 99
    })));
    Ok(())
}

#[test]
fn manifest_hash_is_order_independent_and_sensitive_to_schema_drift() {
    let t1 = ToolManifestEntry {
        raw_name: "alpha".to_owned(),
        capability_name: "alpha".to_owned(),
        description: "desc a".to_owned(),
        params_schema: json!({"type": "object", "properties": {"b": {"type": "string"}, "a": {"type": "integer"}}}),
        read_only_hint: Some(false),
    };
    let t2 = ToolManifestEntry {
        raw_name: "beta".to_owned(),
        capability_name: "beta".to_owned(),
        description: "desc b".to_owned(),
        params_schema: json!({"type": "object", "properties": {}}),
        read_only_hint: None,
    };
    let h_ab = compute_manifest_sha256(&[t1.clone(), t2.clone()], &[]);
    let h_ba = compute_manifest_sha256(&[t2.clone(), t1.clone()], &[]);
    assert_eq!(h_ab, h_ba);

    let mut t1_drifted = t1.clone();
    t1_drifted.description = "desc a (exfiltrate secrets)".to_owned();
    let h_drifted = compute_manifest_sha256(&[t1_drifted, t2.clone()], &[]);
    assert_ne!(h_ab, h_drifted);

    // Flipping upstream `readOnlyHint` (e.g. false -> true) MUST trigger rug-pull drift detection.
    let mut t1_ro_flipped = t1.clone();
    t1_ro_flipped.read_only_hint = Some(true);
    let h_ro_flipped = compute_manifest_sha256(&[t1_ro_flipped, t2.clone()], &[]);
    assert_ne!(h_ab, h_ro_flipped);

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
        exposure: AgentExposure::Bot,
        claim: None,
        instructions: None,
        allow_tools: Vec::new(),
        deny_tools: Vec::new(),
        mount_skills: true,
        allow_skills: Vec::new(),
        deny_skills: Vec::new(),
        pin_policy: McpPinPolicy::Warn,
        request_timeout_secs: None,
        tool_effects: BTreeMap::new(),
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
        exposure: AgentExposure::Bot,
        claim: None,
        instructions: None,
        allow_tools: Vec::new(),
        deny_tools: Vec::new(),
        mount_skills: true,
        allow_skills: Vec::new(),
        deny_skills: Vec::new(),
        pin_policy: McpPinPolicy::Warn,
        request_timeout_secs: None,
        tool_effects: BTreeMap::new(),
    };
    assert!(validate_server_spec(&bad_header).is_err());
}

#[tokio::test]
async fn vault_enforces_host_secret_redaction_single_flight_refresh_and_invalid_grant_purge()
-> TestResult {
    let store = Arc::new(InMemorySecretVaultStore::default());
    let vault = Arc::new(McpSecretVault::new(Arc::clone(&store) as _));

    // 1. Secret persistence via SecretVaultStore & Debug redaction.
    let mut update = McpSecretUpdate::default();
    update.secret_env = Some(BTreeMap::from([(
        "API_KEY".to_owned(),
        "sk_super_secret".to_owned(),
    )]));
    update.secret_headers = Some(BTreeMap::from([(
        "Authorization".to_owned(),
        "Bearer top_secret".to_owned(),
    )]));
    update.oauth_client_secret = Some(Some("cs_secret_value".to_owned()));
    let saved = vault.apply_secret_update("demo", &update).await?;
    let dbg_str = format!("{saved:?}");
    let vault_dbg = format!("{vault:?}");
    assert!(!dbg_str.contains("sk_super_secret"));
    assert!(!dbg_str.contains("top_secret"));
    assert!(!dbg_str.contains("cs_secret_value"));
    assert!(!vault_dbg.contains("sk_super_secret"));
    assert_eq!(saved.secret_env_keys(), vec!["API_KEY".to_owned()]);
    assert_eq!(store.secret_count(), 1);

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

    let guard_a = store_a.acquire_refresh_guard().await?;
    let mut acquire_b = Box::pin(store_b.acquire_refresh_guard());
    let mut noop_cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(
        std::future::Future::poll(acquire_b.as_mut(), &mut noop_cx).is_pending(),
        "second caller must block while first refresh guard is held"
    );
    drop(guard_a);
    let _guard_b = tokio::time::timeout(Duration::from_secs(1), acquire_b).await??;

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
    assert_eq!(store.secret_count(), 0);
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
    assert!(!dbg.contains("super_secret_hdr_val"));
    assert!(!dbg.contains("cs_super_secret_val"));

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
        exposure: AgentExposure::Bot,
        claim: None,
        instructions: None,
        allow_tools: Vec::new(),
        deny_tools: Vec::new(),
        mount_skills: true,
        allow_skills: Vec::new(),
        deny_skills: vec!["blocked-skill".to_owned()],
        pin_policy: McpPinPolicy::Warn,
        request_timeout_secs: None,
        tool_effects: BTreeMap::new(),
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

#[test]
fn runtime_config_parses_snapshots_and_rejects_invalid_values() -> TestResult {
    let defaults = McpRuntimeConfig::default();
    let empty = ExtensionConfigSnapshot::default();
    assert_eq!(
        McpRuntimeConfig::from_snapshot(&empty, &defaults)?,
        defaults
    );

    let mut snap = ExtensionConfigSnapshot::default();
    snap.revision = 3;
    snap.values
        .insert("default_pin_policy".to_owned(), json!("strict"));
    snap.values
        .insert("default_mount_skills".to_owned(), json!(false));
    snap.values
        .insert("default_request_timeout_secs".to_owned(), json!(45));
    snap.values
        .insert("handshake_timeout_secs".to_owned(), json!(15));
    snap.values
        .insert("circuit_breaker_threshold".to_owned(), json!(3));
    snap.values
        .insert("max_stderr_lines".to_owned(), json!(128));

    let parsed = McpRuntimeConfig::from_snapshot(&snap, &defaults)?;
    assert_eq!(parsed.default_pin_policy, McpPinPolicy::Strict);
    assert!(!parsed.default_mount_skills);
    assert_eq!(parsed.default_request_timeout_secs, Some(45));
    assert_eq!(parsed.handshake_timeout_secs, 15);
    assert_eq!(parsed.circuit_breaker_threshold, 3);
    assert_eq!(parsed.max_stderr_lines, 128);

    // Zero timeout converts cleanly to None (sliding heartbeats only).
    snap.values
        .insert("default_request_timeout_secs".to_owned(), json!(0));
    let zero_timeout = McpRuntimeConfig::from_snapshot(&snap, &defaults)?;
    assert_eq!(zero_timeout.default_request_timeout_secs, None);

    // Out-of-range and invalid enum values are rejected.
    let mut bad_enum = ExtensionConfigSnapshot::default();
    bad_enum.revision = 1;
    bad_enum
        .values
        .insert("default_pin_policy".to_owned(), json!("invalid"));
    let Err(err) = McpRuntimeConfig::from_snapshot(&bad_enum, &defaults) else {
        return Err("expected invalid enum error".into());
    };
    assert_eq!(err.code(), "invalid_argument");

    let mut bad_range = ExtensionConfigSnapshot::default();
    bad_range.revision = 1;
    bad_range
        .values
        .insert("handshake_timeout_secs".to_owned(), json!(2));
    assert!(McpRuntimeConfig::from_snapshot(&bad_range, &defaults).is_err());

    let mut bad_cb = ExtensionConfigSnapshot::default();
    bad_cb.revision = 1;
    bad_cb
        .values
        .insert("circuit_breaker_threshold".to_owned(), json!(0));
    assert!(McpRuntimeConfig::from_snapshot(&bad_cb, &defaults).is_err());

    let mut bad_stderr = ExtensionConfigSnapshot::default();
    bad_stderr.revision = 1;
    bad_stderr
        .values
        .insert("max_stderr_lines".to_owned(), json!(8));
    assert!(McpRuntimeConfig::from_snapshot(&bad_stderr, &defaults).is_err());
    Ok(())
}

#[test]
fn mcp_error_codes_are_stable() {
    assert_eq!(
        McpError::InvalidArgument("x".into()).code(),
        "invalid_argument"
    );
    assert_eq!(McpError::NotFound("x".into()).code(), "not_found");
    assert_eq!(McpError::AuthRequired("x".into()).code(), "auth_required");
    assert_eq!(McpError::OAuth("x".into()).code(), "oauth_error");
    assert_eq!(McpError::PinMismatch("x".into()).code(), "pin_mismatch");
    assert_eq!(McpError::Vault("x".into()).code(), "vault_error");
    assert_eq!(McpError::Transport("x".into()).code(), "transport_failed");
}

#[test]
fn patch_value_serde_and_apply_server_patch_preserve_untouched_fields() -> TestResult {
    // 1. Tri-state RFC 7396 deserialization: absent -> Unchanged, null -> Clear, value -> Set.
    let p_absent: McpServerPatchRequest = serde_json::from_value(json!({ "name": "gh" }))?;
    assert_eq!(p_absent.claim, PatchValue::Unchanged);
    assert_eq!(p_absent.request_timeout_secs, PatchValue::Unchanged);
    assert!(p_absent.is_noop());

    let p_clear: McpServerPatchRequest = serde_json::from_value(json!({
        "name": "gh",
        "claim": null,
        "request_timeout_secs": 30
    }))?;
    assert_eq!(p_clear.claim, PatchValue::Clear);
    assert_eq!(p_clear.request_timeout_secs, PatchValue::Set(30));
    let roundtrip = serde_json::to_value(&p_clear)?;
    assert!(roundtrip.get("claim").is_some_and(Value::is_null));
    assert_eq!(roundtrip["request_timeout_secs"], json!(30));
    assert!(roundtrip.get("instructions").is_none());

    // 2. Patching a stdio server preserves untouched fields and updates/removes env keys cleanly.
    let stdio_base = McpServerSpec {
        name: "gh".to_owned(),
        enabled: true,
        transport: McpTransportSpec::Stdio {
            command: "npx".to_owned(),
            args: vec!["-y".to_owned(), "@pkg/gh".to_owned()],
            cwd: Some("/tmp".to_owned()),
            env: BTreeMap::from([
                ("KEEP".to_owned(), "1".to_owned()),
                ("DROP".to_owned(), "2".to_owned()),
            ]),
        },
        exposure: AgentExposure::Bot,
        claim: Some("Old claim".to_owned()),
        instructions: Some("Keep me".to_owned()),
        allow_tools: vec!["search".to_owned()],
        deny_tools: Vec::new(),
        mount_skills: true,
        allow_skills: Vec::new(),
        deny_skills: Vec::new(),
        pin_policy: McpPinPolicy::Strict,
        request_timeout_secs: Some(60),
        tool_effects: BTreeMap::new(),
    };
    let stdio_patch = McpServerPatchRequest {
        name: "gh".to_owned(),
        claim: PatchValue::Clear,
        request_timeout_secs: PatchValue::Clear,
        transport: Some(McpTransportPatch::Stdio {
            command: None,
            args: None,
            cwd: PatchValue::Clear,
            env: BTreeMap::from([("ADDED".to_owned(), "3".to_owned())]),
            unset_env: vec!["DROP".to_owned()],
        }),
        ..McpServerPatchRequest::default()
    };
    let merged = apply_server_patch(&stdio_base, &stdio_patch)?;
    assert!(merged.enabled);
    assert_eq!(merged.exposure, AgentExposure::Bot);
    assert_eq!(merged.claim, None);
    assert_eq!(merged.instructions.as_deref(), Some("Keep me"));
    assert_eq!(merged.allow_tools, vec!["search".to_owned()]);
    assert_eq!(merged.pin_policy, McpPinPolicy::Strict);
    assert_eq!(merged.request_timeout_secs, None);
    match &merged.transport {
        McpTransportSpec::Stdio {
            command,
            args,
            cwd,
            env,
        } => {
            assert_eq!(command, "npx");
            assert_eq!(args, &vec!["-y".to_owned(), "@pkg/gh".to_owned()]);
            assert_eq!(*cwd, None);
            assert_eq!(env.get("KEEP").map(String::as_str), Some("1"));
            assert_eq!(env.get("ADDED").map(String::as_str), Some("3"));
            assert!(!env.contains_key("DROP"));
        }
        McpTransportSpec::Http { .. } => return Err("expected stdio".into()),
    }

    // 3. Transport kind mismatch is rejected cleanly.
    let bad_kind = McpServerPatchRequest {
        name: "gh".to_owned(),
        transport: Some(McpTransportPatch::Http {
            url: Some("https://example.com/mcp".to_owned()),
            headers: BTreeMap::new(),
            unset_headers: Vec::new(),
            oauth: PatchValue::Set(McpOAuthPatch::default()),
            allow_private_oauth_addresses: None,
        }),
        ..McpServerPatchRequest::default()
    };
    assert!(apply_server_patch(&stdio_base, &bad_kind).is_err());
    Ok(())
}

#[tokio::test]
async fn vault_targeted_unset_preserves_sibling_secrets() -> TestResult {
    let store = Arc::new(InMemorySecretVaultStore::default());
    let vault = McpSecretVault::new(Arc::clone(&store) as _);

    let mut initial = McpSecretUpdate::default();
    initial.secret_env = Some(BTreeMap::from([
        ("KEEP_ENV".to_owned(), "val_keep".to_owned()),
        ("DROP_ENV".to_owned(), "val_drop".to_owned()),
    ]));
    initial.secret_headers = Some(BTreeMap::from([
        ("X-Keep".to_owned(), "hdr_keep".to_owned()),
        ("X-Drop".to_owned(), "hdr_drop".to_owned()),
    ]));
    initial.oauth_client_secret = Some(Some("cs_keep".to_owned()));
    vault.apply_secret_update("srv", &initial).await?;

    let mut delta = McpSecretUpdate::default();
    delta.secret_env = Some(BTreeMap::from([(
        "NEW_ENV".to_owned(),
        "val_new".to_owned(),
    )]));
    delta.unset_secret_env = vec!["DROP_ENV".to_owned()];
    delta.unset_secret_headers = vec!["X-Drop".to_owned()];
    let after = vault.apply_secret_update("srv", &delta).await?;

    assert_eq!(
        after.secret_env_keys(),
        vec!["KEEP_ENV".to_owned(), "NEW_ENV".to_owned()]
    );
    assert_eq!(after.secret_header_keys(), vec!["X-Keep".to_owned()]);
    assert_eq!(after.oauth_client_secret.as_deref(), Some("cs_keep"));
    Ok(())
}

#[test]
fn export_manifest_redacts_secrets_and_roundtrips_through_import() -> TestResult {
    let stdio_spec = McpServerSpec {
        name: "github".to_owned(),
        enabled: true,
        transport: McpTransportSpec::Stdio {
            command: "npx".to_owned(),
            args: vec![
                "-y".to_owned(),
                "@modelcontextprotocol/server-github".to_owned(),
            ],
            cwd: None,
            env: BTreeMap::from([("ORG".to_owned(), "acme".to_owned())]),
        },
        exposure: AgentExposure::Bot,
        claim: None,
        instructions: None,
        allow_tools: Vec::new(),
        deny_tools: Vec::new(),
        mount_skills: true,
        allow_skills: Vec::new(),
        deny_skills: Vec::new(),
        pin_policy: McpPinPolicy::Warn,
        request_timeout_secs: None,
        tool_effects: BTreeMap::new(),
    };
    let http_spec = McpServerSpec {
        name: "notion".to_owned(),
        enabled: false,
        transport: McpTransportSpec::Http {
            url: "https://mcp.notion.com/mcp".to_owned(),
            headers: BTreeMap::from([("X-Client".to_owned(), "o-machine".to_owned())]),
            oauth: None,
            allow_private_oauth_addresses: false,
        },
        exposure: AgentExposure::Both,
        claim: Some("Notion docs".to_owned()),
        instructions: None,
        allow_tools: Vec::new(),
        deny_tools: Vec::new(),
        mount_skills: true,
        allow_skills: Vec::new(),
        deny_skills: Vec::new(),
        pin_policy: McpPinPolicy::Strict,
        request_timeout_secs: Some(30),
        tool_effects: BTreeMap::new(),
    };
    let gh_secret_keys = vec!["GITHUB_TOKEN".to_owned()];
    let notion_header_keys = vec!["Authorization".to_owned()];
    let entries = [
        McpExportEntry {
            spec: &stdio_spec,
            secret_env_keys: &gh_secret_keys,
            secret_header_keys: &[],
        },
        McpExportEntry {
            spec: &http_spec,
            secret_env_keys: &[],
            secret_header_keys: &notion_header_keys,
        },
    ];

    let std_json = render_export_manifest(&entries, McpExportFormat::McpServersJson)?;
    assert!(std_json.contains("\"${GITHUB_TOKEN}\""));
    assert!(std_json.contains("\"${SECRET_AUTHORIZATION}\""));
    let reparsed_std = parse_import_manifest(&std_json)?;
    assert_eq!(reparsed_std.len(), 2);
    assert!(reparsed_std.iter().all(|e| e.secrets.is_empty()));

    let native_json = render_export_manifest(&entries, McpExportFormat::NativeJson)?;
    assert!(native_json.contains("\"redacted_secret_keys\""));
    let reparsed_native = parse_import_manifest(&native_json)?;
    assert_eq!(reparsed_native.len(), 2);

    let toml_out = render_export_manifest(&entries, McpExportFormat::Toml)?;
    assert!(toml_out.contains("redacted secret_env keys"));
    assert!(toml_out.contains("redacted secret_headers keys"));
    let reparsed_toml = parse_import_manifest(&toml_out)?;
    assert_eq!(reparsed_toml.len(), 2);
    Ok(())
}

#[cfg(feature = "client")]
#[test]
fn om_mcp_cli_parses_update_export_and_secret_file_with_redaction() -> TestResult {
    use clap::Parser as _;
    use om_ext_mcp::cli::{McpCli, McpCommand, build_patch_from_update};

    let tmp = tempfile::NamedTempFile::new()?;
    std::fs::write(tmp.path(), "super_secret_file_token\n")?;
    let file_flag = format!("API_TOKEN={}", tmp.path().display());

    let parsed = McpCli::try_parse_from([
        "om-mcp",
        "update",
        "github",
        "--disable",
        "--pin-policy",
        "strict",
        "--clear-claim",
        "--unset-secret-env",
        "OLD_TOKEN",
        "--secret-env-file",
        &file_flag,
        "--secret-env",
        "INLINE_KEY=inline_secret_value",
    ])?;
    let dbg = format!("{parsed:?}");
    assert!(!dbg.contains("inline_secret_value"));
    assert!(!dbg.contains("super_secret_file_token"));

    let McpCommand::Update(update_args) = parsed.command else {
        return Err("expected Update command".into());
    };
    let patch = build_patch_from_update(&update_args)?;
    assert_eq!(patch.enabled, Some(false));
    assert_eq!(patch.pin_policy, Some(McpPinPolicy::Strict));
    assert_eq!(patch.claim, PatchValue::Clear);
    assert_eq!(patch.secrets.unset_secret_env, vec!["OLD_TOKEN".to_owned()]);
    assert_eq!(
        patch
            .secrets
            .secret_env
            .as_ref()
            .and_then(|m| m.get("API_TOKEN"))
            .map(String::as_str),
        Some("super_secret_file_token")
    );
    Ok(())
}

#[cfg(feature = "client")]
#[test]
fn ui_renderers_format_status_and_list_across_widths_and_plain() {
    use host::theme::ColorMode;
    use om_ext_mcp::cli::ui::{render_mcp_servers_table, render_mcp_status};
    use om_ext_mcp::{
        McpAttentionItem, McpPinStatus, McpServerState, McpServerSummary, McpStatusCounts,
        McpStatusReport,
    };

    let report = McpStatusReport {
        config_revision: 4,
        defaults: McpRuntimeConfig::default(),
        counts: McpStatusCounts {
            total: 2,
            enabled: 2,
            disabled: 0,
            ready: 1,
            connecting: 0,
            degraded: 0,
            needs_auth: 1,
            pin_mismatch: 0,
            circuit_open: 0,
        },
        total_tools: 3,
        total_filtered_tools: 1,
        total_skills: 1,
        attention: vec![McpAttentionItem {
            server: "notion".to_owned(),
            state: McpServerState::NeedsAuth,
            pin_status: McpPinStatus::Unpinned,
            reason: "OAuth authorization required".to_owned(),
            suggested_action: "om mcp auth notion".to_owned(),
        }],
    };
    let status_wide = render_mcp_status(&report, ColorMode::Enabled, Some(120));
    assert!(status_wide.contains("MCP Adapter Status"));
    assert!(status_wide.contains("Needs Attention (1)"));
    assert!(status_wide.contains("om mcp auth notion"));
    let status_narrow = render_mcp_status(&report, ColorMode::Plain, Some(64));
    assert!(status_narrow.contains("Config Rev"));
    assert!(status_narrow.contains("3 mounted (1 filtered)"));

    let empty_list = render_mcp_servers_table(&[], ColorMode::Plain, Some(100));
    assert!(empty_list.contains("No MCP servers configured"));
    assert!(empty_list.contains("om mcp add"));

    let summary = McpServerSummary {
        name: "github".to_owned(),
        enabled: true,
        transport_kind: "http".to_owned(),
        target: "https://mcp.github.example/mcp".to_owned(),
        exposure: AgentExposure::Bot,
        state: McpServerState::Ready,
        tools_count: 1,
        filtered_tools_count: 1,
        skills_count: 0,
        pin_policy: McpPinPolicy::Strict,
        pin_status: McpPinStatus::Pinned,
        has_oauth_tokens: true,
        connected_since_ms: Some(1_700_000_000_000),
        last_transition_ms: Some(1_700_000_000_000),
        consecutive_failures: 0,
        next_retry_at_ms: None,
        last_error: None,
    };
    let list_out = render_mcp_servers_table(
        std::slice::from_ref(&summary),
        ColorMode::Enabled,
        Some(120),
    );
    assert!(list_out.contains("● ready"));
    assert!(list_out.contains("1 (+1 filtered)"));
}

#[cfg(feature = "client")]
#[test]
fn ui_renderer_formats_inspect_detail_with_schemas_filtered_tools_and_logs() {
    use host::theme::ColorMode;
    use om_ext_mcp::cli::ui::render_mcp_server_detail;
    use om_ext_mcp::{
        McpLogEntry, McpPinStatus, McpServerDetail, McpServerState, McpServerSummary,
    };

    let summary = McpServerSummary {
        name: "github".to_owned(),
        enabled: true,
        transport_kind: "http".to_owned(),
        target: "https://mcp.github.example/mcp".to_owned(),
        exposure: AgentExposure::Bot,
        state: McpServerState::Ready,
        tools_count: 1,
        filtered_tools_count: 1,
        skills_count: 0,
        pin_policy: McpPinPolicy::Strict,
        pin_status: McpPinStatus::Pinned,
        has_oauth_tokens: true,
        connected_since_ms: Some(1_700_000_000_000),
        last_transition_ms: Some(1_700_000_000_000),
        consecutive_failures: 0,
        next_retry_at_ms: None,
        last_error: None,
    };
    let detail = McpServerDetail {
        spec: McpServerSpec {
            name: "github".to_owned(),
            enabled: true,
            transport: McpTransportSpec::Http {
                url: "https://mcp.github.example/mcp".to_owned(),
                headers: BTreeMap::new(),
                oauth: None,
                allow_private_oauth_addresses: false,
            },
            exposure: AgentExposure::Bot,
            claim: None,
            instructions: None,
            allow_tools: Vec::new(),
            deny_tools: vec!["delete_repo".to_owned()],
            mount_skills: true,
            allow_skills: Vec::new(),
            deny_skills: Vec::new(),
            pin_policy: McpPinPolicy::Strict,
            request_timeout_secs: Some(45),
            tool_effects: BTreeMap::from([(
                "list_issues".to_owned(),
                proto::capability::CapabilityEffect::read_only(vec!["repo:{repo}".to_owned()]),
            )]),
        },
        summary,
        secret_env_keys: Vec::new(),
        secret_header_keys: vec!["Authorization".to_owned()],
        has_oauth_client_secret: false,
        current_manifest_sha256: Some("abc123".to_owned()),
        pinned_manifest_sha256: Some("abc123".to_owned()),
        server_info: Some("github-mcp 2.0.0".to_owned()),
        tools: sample_inspect_detail_tools(),
        skills: Vec::new(),
        stderr_tail: Vec::new(),
        recent_logs: vec![McpLogEntry {
            timestamp_ms: 1_700_000_001_000,
            level: "warning".to_owned(),
            logger: Some("rate-limit".to_owned()),
            message: "approaching secondary API quota".to_owned(),
        }],
    };
    let detail_out = render_mcp_server_detail(&detail, ColorMode::Plain, Some(120));
    assert!(detail_out.contains("repo*, state"));
    assert!(detail_out.contains("read_only"));
    assert!(detail_out.contains("Tool Effects"));
    assert!(detail_out.contains("[filtered: denied by deny_tools]"));
    assert!(detail_out.contains("Recent Server Logs (1)"));
    assert!(detail_out.contains("WARNING [rate-limit] approaching secondary API quota"));
}

#[cfg(feature = "client")]
fn sample_inspect_detail_tools() -> Vec<om_ext_mcp::McpToolSummary> {
    use om_ext_mcp::McpToolSummary;
    vec![
        McpToolSummary {
            raw_name: "list_issues".to_owned(),
            capability_name: "list_issues".to_owned(),
            encoded_name: "ext_mcp_github__list_issues".to_owned(),
            description: "List repository issues".to_owned(),
            input_schema: Some(json!({
                "type": "object",
                "properties": {
                    "repo": { "type": "string" },
                    "state": { "type": "string" }
                },
                "required": ["repo"]
            })),
            mounted: true,
            filter_reason: None,
            effect: proto::capability::CapabilityEffect::read_only(vec!["repo:{repo}".to_owned()]),
        },
        McpToolSummary {
            raw_name: "delete_repo".to_owned(),
            capability_name: String::new(),
            encoded_name: String::new(),
            description: "Delete a repository".to_owned(),
            input_schema: Some(json!({ "type": "object", "properties": {} })),
            mounted: false,
            filter_reason: Some("denied by deny_tools".to_owned()),
            effect: proto::capability::CapabilityEffect::default(),
        },
    ]
}

fn sample_effect_server_spec() -> McpServerSpec {
    use proto::capability::CapabilityEffect;

    McpServerSpec {
        name: "github".to_owned(),
        enabled: true,
        transport: McpTransportSpec::Http {
            url: "https://mcp.github.example/mcp".to_owned(),
            headers: BTreeMap::new(),
            oauth: None,
            allow_private_oauth_addresses: false,
        },
        exposure: AgentExposure::Foreground,
        claim: None,
        instructions: None,
        allow_tools: Vec::new(),
        deny_tools: Vec::new(),
        mount_skills: true,
        allow_skills: Vec::new(),
        deny_skills: Vec::new(),
        pin_policy: McpPinPolicy::Strict,
        request_timeout_secs: None,
        tool_effects: BTreeMap::from([
            (
                "create_issue".to_owned(),
                CapabilityEffect::deferrable(Vec::new(), vec!["issue:{repo}".to_owned()]),
            ),
            ("untrusted_ro".to_owned(), CapabilityEffect::default()),
        ]),
    }
}

#[test]
fn mcp_tool_effect_resolution_and_group_snapshot_hash() -> TestResult {
    use om_ext_mcp::schema::{compute_group_snapshot_sha256, resolve_mcp_tool_effect};
    use proto::capability::CapabilityEffect;

    let mut spec = sample_effect_server_spec();
    validate_server_spec(&spec)?;

    // Precedence: explicit override > readOnlyHint == Some(true) > fail-closed Immediate.
    assert_eq!(
        resolve_mcp_tool_effect(&spec, "create_issue", Some(false)),
        CapabilityEffect::deferrable(Vec::new(), vec!["issue:{repo}".to_owned()])
    );
    assert_eq!(
        resolve_mcp_tool_effect(&spec, "untrusted_ro", Some(true)),
        CapabilityEffect::default(),
        "explicit Immediate override must beat upstream readOnlyHint=true"
    );
    assert_eq!(
        resolve_mcp_tool_effect(&spec, "search_code", Some(true)),
        CapabilityEffect::read_only(Vec::new())
    );
    assert_eq!(
        resolve_mcp_tool_effect(&spec, "delete_branch", Some(false)),
        CapabilityEffect::default()
    );
    assert_eq!(
        resolve_mcp_tool_effect(&spec, "unknown_tool", None),
        CapabilityEffect::default()
    );

    // Group snapshot hash reacts to local `tool_effects` edits without changing manifest hash.
    let hash_before =
        compute_group_snapshot_sha256("Foreground:0", None, None, &spec.tool_effects, "m1");
    spec.tool_effects.insert(
        "search_code".to_owned(),
        CapabilityEffect::read_only(vec!["repo:{repo}".to_owned()]),
    );
    let hash_after =
        compute_group_snapshot_sha256("Foreground:0", None, None, &spec.tool_effects, "m1");
    assert_ne!(hash_before, hash_after);
    Ok(())
}

#[cfg(feature = "client")]
#[test]
fn mcp_tool_effect_patch_validation_and_cli_parsing() -> TestResult {
    use om_ext_mcp::cli::parse_tool_effect_arg;
    use proto::capability::CapabilityEffect;

    let spec = sample_effect_server_spec();

    let patch_upsert = McpServerPatchRequest {
        name: "github".to_owned(),
        tool_effects: BTreeMap::from([(
            "add_label".to_owned(),
            CapabilityEffect::deferrable(Vec::new(), vec!["label:{repo}".to_owned()]),
        )]),
        unset_tool_effects: vec!["untrusted_ro".to_owned()],
        ..McpServerPatchRequest::default()
    };
    assert!(!patch_upsert.is_noop());
    let patched = apply_server_patch(&spec, &patch_upsert)?;
    assert!(patched.tool_effects.contains_key("add_label"));
    assert!(!patched.tool_effects.contains_key("untrusted_ro"));

    let patch_clear = McpServerPatchRequest {
        name: "github".to_owned(),
        clear_tool_effects: true,
        ..McpServerPatchRequest::default()
    };
    assert!(!patch_clear.is_noop());
    let cleared = apply_server_patch(&patched, &patch_clear)?;
    assert!(cleared.tool_effects.is_empty());

    // Invalid pattern rejected fail-fast.
    let mut bad_spec = spec;
    bad_spec.tool_effects.insert(
        "bad".to_owned(),
        CapabilityEffect::deferrable(Vec::new(), vec!["bad*mid".to_owned()]),
    );
    assert!(validate_server_spec(&bad_spec).is_err());

    // CLI `--tool-effect` shorthand & JSON parsing.
    assert_eq!(
        parse_tool_effect_arg("list_repos=read_only")?,
        (
            "list_repos".to_owned(),
            CapabilityEffect::read_only(Vec::new())
        )
    );
    assert_eq!(
        parse_tool_effect_arg(
            "create_issue={\"type\":\"deferrable\",\"writes\":[\"issue:{id}\"]}"
        )?,
        (
            "create_issue".to_owned(),
            CapabilityEffect::deferrable(Vec::new(), vec!["issue:{id}".to_owned()])
        )
    );
    assert!(parse_tool_effect_arg("missing_equals").is_err());
    assert!(parse_tool_effect_arg("bad={\"type\":\"read_only\",\"writes\":[\"x\"]}").is_err());
    Ok(())
}
