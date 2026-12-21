// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use o_machine_server::ServerError;
use o_machine_server::assembly::run_preflight_with_env;
use o_machine_server::cli::init::{InitArgs, build_init_config_with_env};
use o_machine_server::config::{
    CliConfigOverrides, DaemonConfig, LogFormat, LogRotation, ProviderEntry, RateLimitSection,
    SqliteSyncMode, StorageSection,
};
use o_machine_server::env::{
    EnvVarStatus, OMACHINE_ADVERTISED_ENDPOINTS, OMACHINE_BIND, OMACHINE_BOT_MODEL,
    OMACHINE_DEFAULT_MODEL, OMACHINE_DISCOVER_FROM_ENV, OMACHINE_LOG, OMACHINE_LOG_FILE_ENABLED,
    OMACHINE_LOG_FORMAT, OMACHINE_RECOVERY_KEY, OMACHINE_STORAGE_BACKEND, OMACHINE_TRUSTED_PROXIES,
    OMACHINE_UTILITY_MODEL, OMACHINE_WORKSPACE_DIR, RUST_LOG, env_status_snapshot_from,
    expand_env_placeholder_with,
};
use oracle::{ModelCatalog, WireProtocol};

use crate::TestResult;

#[test]
fn valid_config_parses_validates_and_builds_oracle_with_headers() -> TestResult {
    let raw = r#"
schema_version = 1

[server]
bind = "127.0.0.1:9090"
advertised_endpoints = ["https://om.example.com", "http://100.64.0.1:9090"]
ping_interval_secs = 15
pong_timeout_secs = 40
max_blob_upload_mb = 25
shutdown_timeout_secs = 10

[storage]
backend = "in_memory"

[workspace]
dir = "cloud-work"

[logging]
level = "info,gateway=debug"
format = "json"

[logging.file]
enabled = true
file_prefix = "o-machine-server"
rotation = "hourly"
max_files = 24

[kernel]
default_model = "smart"
bot_model = "fast"
utility_model = "mini"
capability_idle_timeout_secs = 90

[oracle]
discover_from_env = false

[oracle.providers.local]
protocol = "open_ai_chat"
base_url = "http://127.0.0.1:11434/v1"
api_key = "${LOCAL_TOKEN}"

[oracle.providers.local.headers]
X-Tenant = "personal"
X-Secret-Header = "${HEADER_SECRET}"

[[oracle.routes.smart]]
provider = "local"
model = "qwen3:32b"
"#;

    for url in [
        format!("iroh://{}", "a".repeat(64)),
        "wss://example.com".to_owned(),
    ] {
        let invalid = DaemonConfig::parse_toml(&raw.replace("http://127.0.0.1:11434/v1", &url))?;
        assert!(invalid.validate().is_err(), "Oracle accepted {url}");
    }
    let cfg = DaemonConfig::parse_toml(raw)?;
    cfg.validate()?;
    assert_eq!(cfg.storage, StorageSection::InMemory {});
    assert_eq!(cfg.workspace.dir, PathBuf::from("cloud-work"));
    assert_eq!(cfg.logging.format, LogFormat::Json);
    assert!(cfg.logging.file.enabled);
    assert_eq!(cfg.logging.file.rotation, LogRotation::Hourly);
    assert_eq!(cfg.logging.file.max_files, 24);
    assert_eq!(cfg.kernel.default_model, "smart");
    assert_eq!(cfg.kernel.bot_model.as_deref(), Some("fast"));
    assert_eq!(cfg.kernel.utility_model.as_deref(), Some("mini"));

    let env_map = BTreeMap::from([
        ("LOCAL_TOKEN", "tok-live-123"),
        ("HEADER_SECRET", "hdr-secret"),
    ]);
    let lookup = |k: &str| env_map.get(k).map(|v| (*v).to_owned());

    let oracle_cfg = cfg.to_oracle_config_with_env(&ModelCatalog::builtin(), lookup)?;
    let local = oracle_cfg
        .providers
        .get("local")
        .ok_or("missing local provider")?;
    assert_eq!(local.protocol, WireProtocol::OpenAiChat);
    assert_eq!(local.api_key.as_deref(), Some("tok-live-123"));
    assert_eq!(
        local.headers.get("X-Secret-Header").map(String::as_str),
        Some("hdr-secret")
    );
    assert!(oracle_cfg.routes.contains_key("smart"));

    let preflight = run_preflight_with_env(&cfg, lookup)?;
    assert_eq!(preflight.storage_backend, "in_memory");
    assert!(preflight.storage_volatile);
    assert_eq!(preflight.configured_providers, 1);
    assert_eq!(preflight.route_aliases, 1);
    Ok(())
}

#[test]
fn deny_unknown_fields_rejects_typos_and_unknown_backends() {
    let typo_toml = "
[server]
max_blob_bytes = 1048576
";
    assert!(
        DaemonConfig::parse_toml(typo_toml).is_err(),
        "unknown field must be rejected by deny_unknown_fields"
    );

    let bad_storage = r#"
[storage]
backend = "unknown_db"
"#;
    assert!(DaemonConfig::parse_toml(bad_storage).is_err());
}

#[test]
fn validation_catches_schema_bounds_workspace_logging_urls_and_routes() {
    let bad_schema = DaemonConfig {
        schema_version: 99,
        ..DaemonConfig::default()
    };
    assert!(matches!(
        bad_schema.validate(),
        Err(ServerError::Validation(_))
    ));

    let mut bad_bind = DaemonConfig::default();
    "not-a-socket-addr".clone_into(&mut bad_bind.server.bind);
    assert!(matches!(
        bad_bind.validate(),
        Err(ServerError::Validation(_))
    ));

    let mut bad_timeouts = DaemonConfig::default();
    bad_timeouts.server.ping_interval_secs = 30;
    bad_timeouts.server.pong_timeout_secs = 31;
    assert!(matches!(
        bad_timeouts.validate(),
        Err(ServerError::Validation(_))
    ));
    bad_timeouts.server.pong_timeout_secs = 32;
    assert!(bad_timeouts.validate().is_ok());

    let mut bad_workspace = DaemonConfig::default();
    bad_workspace.workspace.dir = PathBuf::from("../escape");
    assert!(matches!(
        bad_workspace.validate(),
        Err(ServerError::Validation(_))
    ));

    let mut bad_log_prefix = DaemonConfig::default();
    "sub/dir".clone_into(&mut bad_log_prefix.logging.file.file_prefix);
    assert!(matches!(
        bad_log_prefix.validate(),
        Err(ServerError::Validation(_))
    ));

    let mut zero_log_files = DaemonConfig::default();
    zero_log_files.logging.file.max_files = 0;
    assert!(matches!(
        zero_log_files.validate(),
        Err(ServerError::Validation(_))
    ));

    let mut dup_endpoints = DaemonConfig::default();
    dup_endpoints.server.advertised_endpoints = vec![
        "https://om.example.com/".to_owned(),
        "https://om.example.com".to_owned(),
    ];
    assert!(matches!(
        dup_endpoints.validate(),
        Err(ServerError::Validation(_))
    ));

    let mut bad_route = DaemonConfig::default();
    bad_route.oracle.discover_from_env = false;
    bad_route.oracle.routes.insert(
        "default".to_owned(),
        vec![o_machine_server::RouteEntry {
            provider: "missing".to_owned(),
            model: "gpt-5".to_owned(),
        }],
    );
    assert!(matches!(
        bad_route.validate(),
        Err(ServerError::Validation(_))
    ));
}

#[test]
fn storage_validation_and_toml_round_trip() {
    // Default storage is durable `sqlite_fs`; invalid `read_pool_size` fails fast.
    let default_cfg = DaemonConfig::default();
    assert_eq!(default_cfg.storage.backend_name(), "sqlite_fs");
    assert!(!default_cfg.storage.is_volatile());

    let zero_pool = DaemonConfig {
        storage: StorageSection::SqliteFs {
            sync: SqliteSyncMode::Full,
            read_pool_size: 0,
        },
        ..DaemonConfig::default()
    };
    assert!(matches!(
        zero_pool.validate(),
        Err(ServerError::Validation(_))
    ));

    let huge_pool = DaemonConfig {
        storage: StorageSection::SqliteFs {
            sync: SqliteSyncMode::Normal,
            read_pool_size: 65,
        },
        ..DaemonConfig::default()
    };
    assert!(matches!(
        huge_pool.validate(),
        Err(ServerError::Validation(_))
    ));

    let parsed_sqlite = DaemonConfig::parse_toml(
        r#"
[storage]
backend = "sqlite_fs"
sync = "full"
read_pool_size = 8
"#,
    );
    assert!(matches!(
        parsed_sqlite,
        Ok(cfg) if cfg.storage == StorageSection::SqliteFs {
            sync: SqliteSyncMode::Full,
            read_pool_size: 8,
        }
    ));
}

#[test]
fn config_migration_guard_rejects_future_schema_before_unknown_fields_and_isolates_backups() {
    // Newer schema_version with future unknown keys must produce an actionable upgrade error
    // rather than a raw serde `unknown field` parse error.
    let future_toml = r"
schema_version = 99
brand_new_future_flag = true
";
    let Err(err) = DaemonConfig::parse_toml(future_toml) else {
        panic!("expected schema_version 99 to be rejected");
    };
    assert!(
        err.to_string().contains("schema_version 99") && err.to_string().contains("upgrade oms"),
        "expected downgrade refusal message, got: {err}"
    );

    let zero_toml = "schema_version = 0\n";
    assert!(matches!(
        DaemonConfig::parse_toml(zero_toml),
        Err(ServerError::Validation(_))
    ));

    // Agent workspace must never overlap the server backups/ directory.
    let mut bad_ws = DaemonConfig::default();
    bad_ws.workspace.dir = PathBuf::from("backups");
    let root = PathBuf::from("/tmp/o-machine-server-layout-check");
    assert!(matches!(
        o_machine_server::ServerLayout::from_config(&root, &bad_ws),
        Err(ServerError::Validation(_))
    ));
}

#[test]
fn four_tier_precedence_and_secret_redaction_hold() -> TestResult {
    let base = DaemonConfig::parse_toml(
        r#"
[server]
bind = "127.0.0.1:7000"

[kernel]
default_model = "from-toml"
bot_model = "bot-from-toml"

[oracle]
discover_from_env = true

[oracle.providers.openai]
protocol = "open_ai_responses"
base_url = "https://api.openai.com/v1"
api_key = "sk-literal-secret-999"

[oracle.providers.anthropic]
protocol = "anthropic"
base_url = "https://api.anthropic.com/v1"
api_key = "${ANTHROPIC_API_KEY}"
"#,
    )?;

    let env_map = BTreeMap::from([
        (OMACHINE_BIND, "0.0.0.0:8111"),
        (
            OMACHINE_ADVERTISED_ENDPOINTS,
            "https://om.eric.dev, http://100.64.0.2:8111",
        ),
        (OMACHINE_STORAGE_BACKEND, "in_memory"),
        (OMACHINE_WORKSPACE_DIR, "env-workspace"),
        (OMACHINE_LOG, "warn"),
        (RUST_LOG, "debug"), // RUST_LOG overrides OMACHINE_LOG cleanly!
        (OMACHINE_LOG_FORMAT, "json"),
        (OMACHINE_LOG_FILE_ENABLED, "true"),
        (OMACHINE_DEFAULT_MODEL, "from-env"),
        (OMACHINE_BOT_MODEL, ""),
        (OMACHINE_UTILITY_MODEL, "util-env"),
        (OMACHINE_DISCOVER_FROM_ENV, "false"),
    ]);
    let resolved = DaemonConfig::resolve_with_env(
        base,
        |k| env_map.get(k).map(|v| (*v).to_owned()),
        &CliConfigOverrides {
            bind: Some("127.0.0.1:9999".to_owned()),
            storage: None,
            workspace_dir: Some(PathBuf::from("cli-workspace")),
            log_format: Some(LogFormat::Compact),
            log_file_enabled: None,
            self_ops_enabled: None,
            external_extensions: Vec::new(),
        },
    )?;

    assert_eq!(resolved.server.bind, "127.0.0.1:9999");
    assert_eq!(resolved.workspace.dir, PathBuf::from("cli-workspace"));
    assert_eq!(resolved.logging.level, "debug");
    assert_eq!(resolved.logging.format, LogFormat::Compact);
    assert!(resolved.logging.file.enabled);
    assert_eq!(
        resolved.server.advertised_endpoints,
        vec![
            "https://om.eric.dev".to_owned(),
            "http://100.64.0.2:8111".to_owned()
        ]
    );
    assert_eq!(resolved.kernel.default_model, "from-env");
    assert_eq!(resolved.kernel.bot_model, None);
    assert_eq!(resolved.kernel.utility_model.as_deref(), Some("util-env"));
    assert!(!resolved.oracle.discover_from_env);

    let provider: &ProviderEntry = resolved
        .oracle
        .providers
        .get("openai")
        .ok_or("missing openai provider")?;
    let debug_str = format!("{provider:?}");
    assert!(!debug_str.contains("sk-literal-secret-999"));
    assert!(debug_str.contains("[REDACTED]"));

    assert!(expand_env_placeholder_with("${}", |_| None).is_err());
    assert!(expand_env_placeholder_with("${MISSING_KEY}", |_| None).is_err());
    assert_eq!(
        expand_env_placeholder_with("${PRESENT}", |k| (k == "PRESENT").then(|| "ok".to_owned()))?,
        "ok"
    );
    Ok(())
}

#[test]
fn init_inherits_omachine_env_and_registry_redacts_sensitive_vars() -> TestResult {
    let args = InitArgs {
        data_dir: PathBuf::from("/tmp/example"),
        config: None,
        bind: None,
        storage: None,
        workspace: None,
        log_format: None,
        log_file: false,
        no_log_file: false,
        default_model: None,
        name: None,
        handle: None,
        endpoints: Vec::new(),
        non_interactive: true,
        interactive: false,
        flow: None,
        force: false,
        recovery_key_file: None,
    };
    assert!(!args.has_explicit_automation_flags());

    let env_map = BTreeMap::from([
        (OMACHINE_BIND, "0.0.0.0:9095"),
        (OMACHINE_LOG_FORMAT, "json"),
        (OMACHINE_LOG_FILE_ENABLED, "true"),
        (OMACHINE_DEFAULT_MODEL, "smart"),
        (OMACHINE_RECOVERY_KEY, "om-rec-secret-should-never-appear"),
    ]);
    let cfg = build_init_config_with_env(&args, |k| env_map.get(k).map(|v| (*v).to_owned()))?;
    assert_eq!(cfg.server.bind, "0.0.0.0:9095");
    assert_eq!(cfg.logging.format, LogFormat::Json);
    assert!(cfg.logging.file.enabled);
    assert_eq!(cfg.kernel.default_model, "smart");

    // Registry snapshot must mask sensitive env vars while displaying normal ones cleanly.
    let snap = env_status_snapshot_from(|k| env_map.get(k).map(|v| (*v).to_owned()));
    let rec_entry = snap
        .iter()
        .find(|(spec, _)| spec.name == OMACHINE_RECOVERY_KEY)
        .ok_or("missing recovery key spec")?;
    assert_eq!(rec_entry.1, EnvVarStatus::SetRedacted);
    let bind_entry = snap
        .iter()
        .find(|(spec, _)| spec.name == OMACHINE_BIND)
        .ok_or("missing bind spec")?;
    assert_eq!(bind_entry.1, EnvVarStatus::Set("0.0.0.0:9095".to_owned()));
    Ok(())
}

#[test]
fn redacted_config_masks_literal_provider_headers_while_preserving_env_placeholders() -> TestResult
{
    let raw = r#"
[oracle.providers.custom]
protocol = "open_ai_chat"
base_url = "https://api.example.com/v1"
api_key = "sk-literal-secret"

[oracle.providers.custom.headers]
Authorization = "Bearer hardcoded-secret-header"
X-Api-Key = "literal-header-key"
X-Env-Header = "${ENV_HEADER_SECRET}"
"#;
    let cfg = DaemonConfig::parse_toml(raw)?;
    let redacted = cfg.redacted();
    let rendered = cfg.render_redacted_toml()?;
    assert!(!rendered.contains("sk-literal-secret"));
    assert!(!rendered.contains("hardcoded-secret-header"));
    assert!(!rendered.contains("literal-header-key"));
    assert!(rendered.contains("${ENV_HEADER_SECRET}"));
    let custom = redacted
        .oracle
        .providers
        .get("custom")
        .ok_or("missing custom provider")?;
    assert_eq!(custom.api_key.as_deref(), Some("[REDACTED]"));
    assert_eq!(
        custom.headers.get("Authorization").map(String::as_str),
        Some("[REDACTED]")
    );
    assert_eq!(
        custom.headers.get("X-Api-Key").map(String::as_str),
        Some("[REDACTED]")
    );
    assert_eq!(
        custom.headers.get("X-Env-Header").map(String::as_str),
        Some("${ENV_HEADER_SECRET}")
    );
    Ok(())
}

#[test]
fn trusted_proxies_rate_limit_and_plaintext_http_preflight_warnings() -> TestResult {
    let raw = r#"
[server]
bind = "0.0.0.0:8080"
advertised_endpoints = ["https://om.example.com"]
trusted_proxies = ["127.0.0.1/32", "10.0.0.0/8", "::1"]

[server.rate_limit]
enabled = true
identity_per_min = 45
pair_redeem_per_min = 12
auth_failures_per_min = 15
"#;
    let cfg = DaemonConfig::parse_toml(raw)?;
    cfg.validate()?;
    let gw = cfg.to_gateway_server_config();
    assert_eq!(gw.trusted_proxies.len(), 3);
    assert!(gw.rate_limit.enabled);
    assert_eq!(gw.rate_limit.identity_per_min, 45);
    assert_eq!(gw.rate_limit.pair_redeem_per_min, 12);
    assert_eq!(gw.rate_limit.auth_failures_per_min, 15);
    assert_eq!(
        cfg.server.rate_limit,
        RateLimitSection {
            enabled: true,
            identity_per_min: 45,
            pair_redeem_per_min: 12,
            auth_failures_per_min: 15,
            ..RateLimitSection::default()
        }
    );

    // Env overrides for `OMACHINE_TRUSTED_PROXIES` and `OMACHINE_RATE_LIMIT_*`.
    let resolved = DaemonConfig::resolve_with_env(
        DaemonConfig::default(),
        |k| match k {
            OMACHINE_TRUSTED_PROXIES => Some("127.0.0.1, 172.16.0.0/12".to_owned()),
            o_machine_server::env::OMACHINE_RATE_LIMIT_ENABLED => Some("false".to_owned()),
            o_machine_server::env::OMACHINE_RATE_LIMIT_IDENTITY_PER_MIN => Some("99".to_owned()),
            _ => None,
        },
        &CliConfigOverrides::default(),
    )?;
    assert_eq!(
        resolved.server.trusted_proxies,
        vec!["127.0.0.1".to_owned(), "172.16.0.0/12".to_owned()]
    );
    assert!(!resolved.server.rate_limit.enabled);
    assert_eq!(resolved.server.rate_limit.identity_per_min, 99);

    // Invalid CIDR fails fast.
    let mut bad_proxy = DaemonConfig::default();
    bad_proxy.server.trusted_proxies = vec!["10.0.0.0/33".to_owned()];
    assert!(matches!(
        bad_proxy.validate(),
        Err(ServerError::Validation(_))
    ));

    // Properly fronted HTTPS endpoint produces zero plaintext HTTP warnings.
    let secure_report = run_preflight_with_env(&cfg, |_| None)?;
    assert!(
        !secure_report
            .warnings
            .iter()
            .any(|w| w.contains("plaintext") || w.contains("non-loopback")),
        "unexpected network warning for HTTPS config: {:?}",
        secure_report.warnings
    );
    Ok(())
}

#[test]
fn preflight_warns_on_plaintext_wildcard_proxy_and_disabled_public_rate_limits() -> TestResult {
    let mut plaintext_ep = DaemonConfig::default();
    plaintext_ep.server.advertised_endpoints = vec!["http://203.0.113.5:8080".to_owned()];
    let report = run_preflight_with_env(&plaintext_ep, |_| None)?;
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains("non-loopback plaintext endpoint"))
    );

    let mut public_bind = DaemonConfig::default();
    public_bind.server.bind = "0.0.0.0:8080".to_owned();
    let bind_report = run_preflight_with_env(&public_bind, |_| None)?;
    assert!(
        bind_report
            .warnings
            .iter()
            .any(|w| w.contains("non-loopback address without server.advertised_endpoints"))
    );

    let mut dangerous = DaemonConfig::default();
    dangerous.server.bind = "0.0.0.0:8080".to_owned();
    dangerous.server.advertised_endpoints = vec!["https://om.example.com".to_owned()];
    dangerous.server.trusted_proxies = vec!["0.0.0.0/0".to_owned()];
    dangerous.server.rate_limit.enabled = false;
    let danger_report = run_preflight_with_env(&dangerous, |_| None)?;
    assert!(
        danger_report
            .warnings
            .iter()
            .any(|w| w.contains("wildcard CIDR"))
    );
    assert!(
        danger_report
            .warnings
            .iter()
            .any(|w| w.contains("server.rate_limit is partially or fully disabled"))
    );

    let mut https_no_proxy = DaemonConfig::default();
    https_no_proxy.server.advertised_endpoints = vec!["https://om.example.com".to_owned()];
    let proxy_warn_report = run_preflight_with_env(&https_no_proxy, |_| None)?;
    assert!(
        proxy_warn_report
            .warnings
            .iter()
            .any(|w| w.contains("without server.trusted_proxies"))
    );
    Ok(())
}

#[test]
fn kernel_section_parses_validates_and_converts_control_and_signal_guardrails() -> TestResult {
    let parsed = DaemonConfig::parse_toml(
        r"
[kernel]
control_max_hops = 12
signal_max_hops = 5
signal_max_emits_per_minute = 240
",
    )?;
    parsed.validate()?;
    let kcfg = parsed.to_kernel_config();
    assert_eq!(kcfg.control_max_hops, 12);
    assert_eq!(kcfg.signal_max_hops, 5);
    assert_eq!(kcfg.signal_max_emits_per_minute, 240);

    for bad_toml in [
        "[kernel]\ncontrol_max_hops = 0\n",
        "[kernel]\ncontrol_max_hops = 33\n",
        "[kernel]\nsignal_max_hops = 0\n",
        "[kernel]\nsignal_max_hops = 33\n",
    ] {
        let cfg = DaemonConfig::parse_toml(bad_toml)?;
        assert!(matches!(cfg.validate(), Err(ServerError::Validation(_))));
    }
    Ok(())
}

#[test]
fn oracle_retry_section_parses_validates_and_propagates_to_oracle_config() -> TestResult {
    let parsed = DaemonConfig::parse_toml(
        r"
[oracle.retry]
max_retries_per_target = 4
initial_delay_ms = 250
max_delay_ms = 4000
max_retry_after_ms = 15000
",
    )?;
    parsed.validate()?;
    let catalog = oracle::ModelCatalog::builtin();
    let oracle_cfg = parsed.to_oracle_config_with_env(&catalog, |_| None)?;
    assert_eq!(oracle_cfg.retry_policy.max_retries_per_target, 4);
    assert_eq!(oracle_cfg.retry_policy.initial_delay_ms, 250);
    assert_eq!(oracle_cfg.retry_policy.max_delay_ms, 4_000);
    assert_eq!(oracle_cfg.retry_policy.max_retry_after_ms, 15_000);

    let bad_retry = DaemonConfig::parse_toml("[oracle.retry]\nmax_retries_per_target = 11\n")?;
    assert!(matches!(
        bad_retry.validate(),
        Err(ServerError::Validation(_))
    ));
    Ok(())
}

#[test]
fn oracle_media_and_kernel_media_pruning_sections_parse_validate_and_propagate() -> TestResult {
    let parsed = DaemonConfig::parse_toml(
        r"
[kernel]
media_cache_ttl_secs = 600
media_keep_recent_turns = 3

[oracle.media]
target_image_bytes = 524288
max_image_bytes = 2097152
max_image_edge_px = 1568
max_pdf_bytes = 8388608
max_pdf_pages = 50
max_inline_blobs_per_request = 6
max_inline_total_bytes = 8388608
",
    )?;
    parsed.validate()?;

    let kcfg = parsed.to_kernel_config();
    assert_eq!(kcfg.media_cache_ttl, std::time::Duration::from_secs(600));
    assert_eq!(kcfg.media_keep_recent_turns, 3);

    let catalog = oracle::ModelCatalog::builtin();
    let oracle_cfg = parsed.to_oracle_config_with_env(&catalog, |_| None)?;
    assert_eq!(oracle_cfg.media_policy.target_image_bytes, 524_288);
    assert_eq!(oracle_cfg.media_policy.max_image_bytes, 2_097_152);
    assert_eq!(oracle_cfg.media_policy.max_image_edge_px, Some(1_568));
    assert_eq!(oracle_cfg.media_policy.max_pdf_pages, 50);
    assert_eq!(oracle_cfg.media_policy.max_inline_blobs_per_request, 6);

    // Defaults remain omitted when rendering TOML cleanly.
    let rendered_default = DaemonConfig::default().render_redacted_toml()?;
    assert!(!rendered_default.contains("[oracle.media]"));
    assert!(!rendered_default.contains("media_cache_ttl_secs"));

    let bad_media = DaemonConfig::parse_toml(
        "[oracle.media]\ntarget_image_bytes = 4000000\nmax_image_bytes = 2000000\n",
    )?;
    assert!(matches!(
        bad_media.validate(),
        Err(ServerError::Validation(_))
    ));
    Ok(())
}

#[test]
fn kernel_arbiter_model_and_foreground_concurrency_toml_env_and_validation() -> TestResult {
    let parsed = DaemonConfig::parse_toml(
        r#"
[kernel]
arbiter_model = "fast-arbiter"
utility_reasoning_effort = "low"
arbiter_reasoning_effort = "off"

[kernel.foreground_concurrency]
max_concurrent_trajectories = 6
max_rebase_retries = 4
arrival_conflict_threshold = 0.75
validation_conflict_threshold = 0.08
"#,
    )?;
    parsed.validate()?;
    let kcfg = parsed.to_kernel_config();
    assert_eq!(kcfg.arbiter_model.as_deref(), Some("fast-arbiter"));
    assert_eq!(
        kcfg.resolve_slot(proto::ModelSlot::Utility),
        ("default", Some(proto::ReasoningEffort::Low))
    );
    assert_eq!(
        kcfg.resolve_slot(proto::ModelSlot::Arbiter),
        ("fast-arbiter", Some(proto::ReasoningEffort::Off))
    );
    assert_eq!(kcfg.foreground_concurrency.max_concurrent_trajectories, 6);
    assert_eq!(kcfg.foreground_concurrency.max_rebase_retries, 4);
    assert!((kcfg.foreground_concurrency.arrival_conflict_threshold - 0.75).abs() < f64::EPSILON);
    assert!(
        (kcfg.foreground_concurrency.validation_conflict_threshold - 0.08).abs() < f64::EPSILON
    );

    // OMACHINE_ARBITER_MODEL & OMACHINE_{UTILITY,ARBITER}_REASONING_EFFORT override TOML and empty clears them.
    let overridden = DaemonConfig::resolve_with_env(
        parsed.clone(),
        |k| match k {
            o_machine_server::env::OMACHINE_ARBITER_MODEL => Some("env-arbiter".to_owned()),
            o_machine_server::env::OMACHINE_UTILITY_REASONING_EFFORT => Some("medium".to_owned()),
            o_machine_server::env::OMACHINE_ARBITER_REASONING_EFFORT => Some("low".to_owned()),
            _ => None,
        },
        &CliConfigOverrides::default(),
    )?;
    assert_eq!(
        overridden.kernel.arbiter_model.as_deref(),
        Some("env-arbiter")
    );
    assert_eq!(
        overridden.kernel.utility_reasoning_effort,
        Some(proto::ReasoningEffort::Medium)
    );
    assert_eq!(
        overridden.kernel.arbiter_reasoning_effort,
        Some(proto::ReasoningEffort::Low)
    );

    let cleared = DaemonConfig::resolve_with_env(
        parsed,
        |k| match k {
            o_machine_server::env::OMACHINE_ARBITER_MODEL
            | o_machine_server::env::OMACHINE_UTILITY_REASONING_EFFORT
            | o_machine_server::env::OMACHINE_ARBITER_REASONING_EFFORT => Some("   ".to_owned()),
            _ => None,
        },
        &CliConfigOverrides::default(),
    )?;
    assert_eq!(cleared.kernel.arbiter_model, None);
    assert_eq!(cleared.kernel.utility_reasoning_effort, None);
    assert_eq!(cleared.kernel.arbiter_reasoning_effort, None);
    assert_eq!(
        cleared
            .to_kernel_config()
            .resolve_slot(proto::ModelSlot::Arbiter),
        ("default", None)
    );

    // Defaults remain cleanly omitted when rendering starter TOML.
    let rendered_default = DaemonConfig::default().render_redacted_toml()?;
    assert!(!rendered_default.contains("foreground_concurrency"));
    assert!(!rendered_default.contains("arbiter_model"));
    assert!(!rendered_default.contains("utility_reasoning_effort"));
    assert!(!rendered_default.contains("arbiter_reasoning_effort"));

    // Unknown fields and out-of-range thresholds fail fast.
    assert!(
        DaemonConfig::parse_toml("[kernel.foreground_concurrency]\nunknown_key = 1\n").is_err()
    );
    let bad = DaemonConfig::parse_toml(
        "[kernel.foreground_concurrency]\nvalidation_conflict_threshold = 0.0\n",
    )?;
    assert!(matches!(bad.validate(), Err(ServerError::Validation(_))));
    Ok(())
}

#[test]
fn self_ops_section_defaults_env_cli_validation_and_layout_isolation() -> TestResult {
    let default_cfg = DaemonConfig::default();
    assert!(default_cfg.self_ops.enabled);
    assert!(default_cfg.self_ops.ops_bin.is_none());
    assert!(default_cfg.self_ops.om_bin.is_none());
    assert!(
        !default_cfg.render_redacted_toml()?.contains("[self_ops]"),
        "default [self_ops] must stay omitted from clean starter config"
    );

    let from_env = DaemonConfig::resolve_with_env(
        DaemonConfig::default(),
        |k| match k {
            o_machine_server::env::OMACHINE_SELF_OPS => Some("false".to_owned()),
            o_machine_server::env::OMACHINE_SELF_OPS_BIN => Some("/opt/bin/oms-ext-ops".to_owned()),
            o_machine_server::env::OMACHINE_SELF_OPS_OM_BIN => Some("/opt/bin/om".to_owned()),
            _ => None,
        },
        &CliConfigOverrides::default(),
    )?;
    assert!(!from_env.self_ops.enabled);
    assert_eq!(
        from_env.self_ops.ops_bin.as_deref(),
        Some(Path::new("/opt/bin/oms-ext-ops"))
    );
    assert_eq!(
        from_env.self_ops.om_bin.as_deref(),
        Some(Path::new("/opt/bin/om"))
    );

    // CLI `--self-ops` overrides `OMACHINE_SELF_OPS=false`.
    let cli_override = DaemonConfig::resolve_with_env(
        DaemonConfig::default(),
        |k| match k {
            o_machine_server::env::OMACHINE_SELF_OPS => Some("false".to_owned()),
            _ => None,
        },
        &CliConfigOverrides {
            self_ops_enabled: Some(true),
            ..CliConfigOverrides::default()
        },
    )?;
    assert!(cli_override.self_ops.enabled);

    // Empty explicit binary paths fail validation.
    let bad = DaemonConfig::parse_toml("[self_ops]\nops_bin = \"\"\n")?;
    assert!(matches!(bad.validate(), Err(ServerError::Validation(_))));

    // Workspace directory cannot overlap the reserved `self-ops` host directory.
    let tmp = tempfile::tempdir()?;
    let mut overlap_cfg = DaemonConfig::default();
    overlap_cfg.workspace.dir = PathBuf::from(o_machine_server::SELF_OPS_DIR_NAME);
    assert!(o_machine_server::ServerLayout::from_config(tmp.path(), &overlap_cfg).is_err());
    Ok(())
}

#[test]
fn server_iroh_section_defaults_env_overrides_and_validation() -> TestResult {
    let default_cfg = DaemonConfig::default();
    assert!(!default_cfg.server.iroh.enabled);
    assert_eq!(
        default_cfg.server.iroh.relay_mode,
        proto::IrohRelayMode::Default
    );
    assert!(default_cfg.server.iroh.relay_urls.is_empty());
    assert!(!default_cfg.server.iroh.publish_discovery);
    assert!(
        !default_cfg
            .render_redacted_toml()?
            .contains("[server.iroh]"),
        "default [server.iroh] must stay omitted from clean starter config"
    );

    let parsed = DaemonConfig::parse_toml(
        r#"
[server.iroh]
enabled = true
relay_mode = "custom"
relay_urls = ["https://relay-cn.example.com"]
publish_discovery = true
"#,
    )?;
    parsed.validate()?;
    assert!(parsed.server.iroh.enabled);
    assert_eq!(parsed.server.iroh.relay_mode, proto::IrohRelayMode::Custom);
    assert_eq!(
        parsed.server.iroh.relay_urls,
        vec!["https://relay-cn.example.com".to_owned()]
    );
    assert!(parsed.server.iroh.publish_discovery);

    let from_env = DaemonConfig::resolve_with_env(
        DaemonConfig::default(),
        |k| match k {
            o_machine_server::env::OMACHINE_IROH_ENABLED
            | o_machine_server::env::OMACHINE_IROH_PUBLISH_DISCOVERY => Some("true".to_owned()),
            o_machine_server::env::OMACHINE_IROH_RELAY_MODE => Some("custom".to_owned()),
            o_machine_server::env::OMACHINE_IROH_RELAY_URLS => {
                Some("https://r1.example.com, https://r2.example.com".to_owned())
            }
            _ => None,
        },
        &CliConfigOverrides::default(),
    )?;
    assert!(from_env.server.iroh.enabled);
    assert_eq!(
        from_env.server.iroh.relay_mode,
        proto::IrohRelayMode::Custom
    );
    assert_eq!(
        from_env.server.iroh.relay_urls,
        vec![
            "https://r1.example.com".to_owned(),
            "https://r2.example.com".to_owned()
        ]
    );
    assert!(from_env.server.iroh.publish_discovery);

    // Invalid combinations fail fast.
    let custom_empty = DaemonConfig::parse_toml("[server.iroh]\nrelay_mode = \"custom\"\n")?;
    assert!(matches!(
        custom_empty.validate(),
        Err(ServerError::Validation(_))
    ));
    let ignored =
        DaemonConfig::parse_toml("[server.iroh]\nrelay_urls = [\"https://r.example.com\"]\n")?;
    assert!(ignored.validate().is_err());
    let disabled_with_urls = DaemonConfig::parse_toml(
        "[server.iroh]\nrelay_mode = \"disabled\"\nrelay_urls = [\"https://r.example.com\"]\n",
    )?;
    assert!(matches!(
        disabled_with_urls.validate(),
        Err(ServerError::Validation(_))
    ));
    let manual_iroh_advertised = DaemonConfig::parse_toml(
        "[server]\nadvertised_endpoints = [\"iroh://0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\"]\n",
    )?;
    assert!(matches!(
        manual_iroh_advertised.validate(),
        Err(ServerError::Validation(_))
    ));
    assert!(DaemonConfig::parse_toml("[server.iroh]\nunknown = true\n").is_err());
    Ok(())
}
