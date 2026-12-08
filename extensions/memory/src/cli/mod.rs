// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Companion CLI (`om-memory`) automatically dispatched by `om memory ...`.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};
use host::theme::{
    ColorMode, print_json, render_header, render_kv_borderless, render_table, terminal_width,
};
use proto::BotId;
use sdk::cli::ExtensionCliTarget;
use sdk::{GatewayError, OMachineClient};

use crate::client::MemoryControlClient as _;
use crate::contract::{
    BankAclGrantInput, BankPermission, MemoryAclGetRequest, MemoryAclSetRequest,
    MemoryDreamRequest, MemoryError, MemoryExportRequest, MemoryForgetRequest,
    MemoryInspectRequest, MemoryKind, MemoryListRequest, MemoryRememberRequest,
    MemorySearchRequest, ProviderStatus, Result,
};
use crate::env::{detect_color_mode, is_json_env_set};

/// Top-level `om-memory` companion CLI parser.
#[derive(Debug, Parser)]
#[command(
    name = "om-memory",
    version,
    about = "Inspect, search, explain, and govern O-Machine cognitive long-term memory"
)]
pub struct MemoryCli {
    /// Server connection & output flags injected by `om memory ...`.
    #[command(flatten)]
    pub target: ExtensionCliTarget,
    /// Memory operation to execute.
    #[command(subcommand)]
    pub command: MemoryCommand,
}

/// Supported subcommands under `om memory`.
#[derive(Debug, Subcommand)]
pub enum MemoryCommand {
    /// Show SQLite counts, cache readiness, provider status, and active config.
    Status,
    /// Search memories using hybrid cognitive recall.
    Search(SearchArgs),
    /// Search memories and print per-channel score breakdowns (vector/BM25/graph/RRF/rerank).
    Explain(SearchArgs),
    /// List stored memories with optional bank, kind, tag, and history filters.
    List(ListArgs),
    /// Inspect one memory record together with linked entities, edges, and tape evidence.
    Inspect(InspectArgs),
    /// Explicitly add a durable memory into a hierarchical bank.
    Add(AddArgs),
    /// Soft-invalidate an active memory by exact ID or search query.
    Forget(ForgetArgs),
    /// View or modify per-Bot semantic-free bank ACL rules (`bot_bank_acl`).
    Acl {
        /// ACL operation to run.
        #[command(subcommand)]
        action: AclCommand,
    },
    /// List all distinct hierarchical memory banks and active/historical counts.
    Banks,
    /// Run immediate Cold Path sleep-time consolidation (`memory.dream`).
    Dream(DreamArgs),
    /// Inspect standing compiled mental models and `StaticSlot` byte utilization.
    Models,
    /// Export standing mental models and memories as Markdown.
    Export(ExportArgs),
}

/// Arguments for `om memory dream`.
#[derive(Debug, Args)]
pub struct DreamArgs {
    /// Also ingest unprocessed tape spans even when `mode = explicit_only`.
    #[arg(long)]
    pub ingest: bool,
    /// Recompile all standing mental models even if not marked dirty.
    #[arg(long)]
    pub force_compile: bool,
}

/// Arguments for `om memory export`.
#[derive(Debug, Args)]
pub struct ExportArgs {
    /// Optional bank path or `<prefix>/*` pattern restricting exported memories.
    #[arg(long)]
    pub bank: Option<String>,
    /// Include superseded/forgotten historical memories.
    #[arg(long)]
    pub historical: bool,
    /// Omit compiled mental models section from the Markdown output.
    #[arg(long)]
    pub no_models: bool,
    /// Optional output file path (writes to stdout when omitted).
    #[arg(short = 'o', long)]
    pub output: Option<PathBuf>,
}

/// Shared search arguments for `om memory search` and `om memory explain`.
#[derive(Debug, Args)]
pub struct SearchArgs {
    /// Natural-language search query.
    pub query: String,
    /// Optional bank path or `<prefix>/*` pattern filter.
    #[arg(long)]
    pub bank: Option<String>,
    /// Optional epistemic kind (`world`, `experience`, `observation`).
    #[arg(long)]
    pub kind: Option<String>,
    /// Optional tag filter (repeatable).
    #[arg(long = "tag")]
    pub tags: Vec<String>,
    /// Include superseded/forgotten historical memories.
    #[arg(long)]
    pub historical: bool,
    /// Maximum hits to return (`1..=50`, default `8`).
    #[arg(long, default_value_t = 8)]
    pub limit: usize,
    /// Simulate recall from a specific specialist Bot's ACL perspective.
    #[arg(long)]
    pub as_bot: Option<String>,
}

/// Arguments for `om memory list`.
#[derive(Debug, Args)]
pub struct ListArgs {
    /// Optional bank path or `<prefix>/*` pattern filter.
    #[arg(long)]
    pub bank: Option<String>,
    /// Optional epistemic kind (`world`, `experience`, `observation`).
    #[arg(long)]
    pub kind: Option<String>,
    /// Optional tag filter.
    #[arg(long)]
    pub tag: Option<String>,
    /// Include historical memories.
    #[arg(long)]
    pub historical: bool,
    /// Page size (`1..=200`, default `50`).
    #[arg(long, default_value_t = 50)]
    pub limit: usize,
    /// Pagination offset.
    #[arg(long, default_value_t = 0)]
    pub offset: usize,
}

/// Arguments for `om memory inspect`.
#[derive(Debug, Args)]
pub struct InspectArgs {
    /// Target memory ID (e.g. `mem_...`).
    pub memory_id: String,
}

/// Arguments for `om memory add`.
#[derive(Debug, Args)]
pub struct AddArgs {
    /// Self-contained narrative content to store.
    pub content: String,
    /// Target hierarchical bank (defaults to `self/private`).
    #[arg(long)]
    pub bank: Option<String>,
    /// Epistemic kind (`world`, `experience`, `observation`).
    #[arg(long, default_value = "world")]
    pub kind: String,
    /// Optional free-form tags (repeatable).
    #[arg(long = "tag")]
    pub tags: Vec<String>,
    /// Optional explicit entities to link in the associative graph (repeatable).
    #[arg(long = "entity")]
    pub entities: Vec<String>,
}

/// Arguments for `om memory forget`.
#[derive(Debug, Args)]
pub struct ForgetArgs {
    /// Exact memory ID to invalidate.
    pub memory_id: Option<String>,
    /// Search query locating the active memory to invalidate when `memory_id` is omitted.
    #[arg(long)]
    pub query: Option<String>,
    /// Optional bank scope when locating by `--query`.
    #[arg(long)]
    pub bank: Option<String>,
    /// Optional reason recorded alongside invalidation.
    #[arg(long)]
    pub reason: Option<String>,
}

/// Subcommands under `om memory acl`.
#[derive(Debug, Subcommand)]
pub enum AclCommand {
    /// Display explicit ACL rules and resolved effective read/write patterns for a Bot.
    Get {
        /// Target specialist `BotId`.
        bot_id: String,
    },
    /// Grant `read`, `write`, or `read_write` access on a bank pattern to a Bot.
    Grant {
        /// Target specialist `BotId`.
        bot_id: String,
        /// Bank pattern (`*`, exact path, or `<prefix>/*`).
        bank_pattern: String,
        /// Access mode (`read`, `write`, `read_write`).
        #[arg(long, default_value = "read")]
        perm: String,
    },
    /// Revoke an explicit bank pattern grant from a Bot.
    Revoke {
        /// Target specialist `BotId`.
        bot_id: String,
        /// Bank pattern to revoke.
        bank_pattern: String,
    },
    /// Atomically set or replace explicit rules (`<pattern>=<perm>`, repeatable).
    Set {
        /// Target specialist `BotId`.
        bot_id: String,
        /// Rule specs in `<pattern>=<read|write|read_write>` form.
        #[arg(long = "rule")]
        rules: Vec<String>,
        /// Replace all existing explicit rules for this Bot.
        #[arg(long)]
        replace: bool,
    },
}

/// Executes a parsed [`MemoryCli`] command against the connected O-Machine server.
pub async fn dispatch(cli: MemoryCli) -> Result<()> {
    let json_mode = cli.target.is_json(is_json_env_set());
    let color = detect_color_mode();
    let client = cli.target.build_client().map_err(MemoryError::Transport)?;

    match cli.command {
        MemoryCommand::Status => run_status(&client, json_mode, color).await,
        MemoryCommand::Search(args) => run_search(&client, &args, false, json_mode, color).await,
        MemoryCommand::Explain(args) => run_search(&client, &args, true, json_mode, color).await,
        MemoryCommand::List(args) => run_list(&client, &args, json_mode, color).await,
        MemoryCommand::Inspect(args) => run_inspect(&client, &args, json_mode, color).await,
        MemoryCommand::Add(args) => run_add(&client, &args, json_mode, color).await,
        MemoryCommand::Forget(args) => run_forget(&client, &args, json_mode, color).await,
        MemoryCommand::Acl { action } => run_acl(&client, action, json_mode, color).await,
        MemoryCommand::Banks => run_banks(&client, json_mode, color).await,
        MemoryCommand::Dream(args) => run_dream(&client, &args, json_mode, color).await,
        MemoryCommand::Models => run_models(&client, json_mode, color).await,
        MemoryCommand::Export(args) => run_export(&client, &args, json_mode).await,
    }
}

async fn run_status(client: &OMachineClient, json_mode: bool, color: ColorMode) -> Result<()> {
    let report = client.memory_status().await.map_err(map_gateway_err)?;
    if json_mode {
        print_json(&report).map_err(|err| MemoryError::Transport(err.to_string()))?;
        return Ok(());
    }

    println!("{}", render_header("Memory Status", color));
    let rows = vec![
        (
            "Backend",
            format!("{} (schema v{})", report.backend, report.schema_version),
        ),
        (
            "Database",
            format!("{} ({} bytes)", report.db_path, report.db_bytes),
        ),
        (
            "Memories",
            format!(
                "{} active, {} historical ({} banks)",
                report.active_memories, report.historical_memories, report.banks
            ),
        ),
        (
            "Graph",
            format!(
                "{} entities, {} edges ({} episodes, {} cursors)",
                report.entities, report.edges, report.episodes, report.cursors_tracked
            ),
        ),
        (
            "Mental Models",
            format!(
                "{} standing ({} dirty; last_dream_ms={})",
                report.mental_models,
                report.mental_models_dirty,
                report
                    .last_dream_ms
                    .map_or_else(|| "never".to_owned(), |ts| ts.to_string()),
            ),
        ),
        (
            "Embeddings",
            format!(
                "{} ready, {} pending ({}; model={})",
                report.embeddings_ready,
                report.embeddings_pending,
                fmt_provider_status(&report.embedder_status),
                report.embedder_model,
            ),
        ),
        (
            "Reranker",
            format!(
                "{} (model={})",
                fmt_provider_status(&report.reranker_status),
                report.reranker_model,
            ),
        ),
        (
            "HF Endpoint",
            report
                .hf_endpoint_resolved
                .clone()
                .unwrap_or_else(|| "auto".to_owned()),
        ),
        ("Mode", report.config.mode.to_string()),
        (
            "Config Revision",
            format!(
                "rev {} (max_inject={} B, recency_alpha={:.2})",
                report.config_revision, report.config.max_inject_bytes, report.config.recency_alpha
            ),
        ),
    ];
    println!("{}", render_kv_borderless(&rows, color, terminal_width()));
    Ok(())
}

async fn run_search(
    client: &OMachineClient,
    args: &SearchArgs,
    explain: bool,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let kind = args.kind.as_deref().map(MemoryKind::parse).transpose()?;
    let as_bot = args
        .as_bot
        .as_deref()
        .map(|raw| BotId::new(raw).map_err(|err| MemoryError::InvalidArgument(err.to_string())))
        .transpose()?;

    let resp = client
        .memory_search(&MemorySearchRequest {
            query: args.query.clone(),
            bank: args.bank.clone(),
            kind,
            tags: args.tags.clone(),
            since_ms: None,
            until_ms: None,
            include_historical: args.historical,
            limit: Some(args.limit),
            explain,
            as_bot,
        })
        .await
        .map_err(map_gateway_err)?;

    if json_mode {
        print_json(&resp).map_err(|err| MemoryError::Transport(err.to_string()))?;
        return Ok(());
    }

    let title = if explain {
        "Memory Recall Explain"
    } else {
        "Memory Search"
    };
    println!("{}", render_header(title, color));
    if resp.abstained || resp.hits.is_empty() {
        println!(
            "Abstained ({} candidates evaluated, {} ms): {}",
            resp.candidates_evaluated,
            resp.elapsed_ms,
            resp.abstain_reason.as_deref().unwrap_or("no matches")
        );
        return Ok(());
    }

    if explain {
        let headers = [
            "ID", "Bank", "Vec", "BM25", "Graph", "RRF", "Rerank", "Final", "Content",
        ];
        let rows: Vec<Vec<String>> = resp
            .hits
            .iter()
            .map(|h| {
                let ex = h.explain.as_ref();
                vec![
                    h.memory.id.clone(),
                    h.memory.bank.clone(),
                    fmt_opt_f32(ex.and_then(|e| e.vector_sim)),
                    fmt_opt_f32(ex.and_then(|e| e.bm25_score)),
                    fmt_opt_f32(ex.and_then(|e| e.graph_activation)),
                    fmt_opt_f32(ex.map(|e| e.rrf_score)),
                    fmt_opt_f32(ex.and_then(|e| e.rerank_score)),
                    format!("{:.4}", h.score),
                    clip_text(&h.memory.content, 48),
                ]
            })
            .collect();
        println!("{}", render_table(&headers, &rows, &[0, 1], color));
    } else {
        let headers = ["ID", "Bank", "Kind", "Score", "Content"];
        let rows: Vec<Vec<String>> = resp
            .hits
            .iter()
            .map(|h| {
                vec![
                    h.memory.id.clone(),
                    h.memory.bank.clone(),
                    h.memory.kind.to_string(),
                    format!("{:.4}", h.score),
                    clip_text(&h.memory.content, 72),
                ]
            })
            .collect();
        println!("{}", render_table(&headers, &rows, &[0, 1, 2, 3], color));
    }
    Ok(())
}

async fn run_list(
    client: &OMachineClient,
    args: &ListArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let kind = args.kind.as_deref().map(MemoryKind::parse).transpose()?;
    let resp = client
        .memory_list(&MemoryListRequest {
            bank: args.bank.clone(),
            kind,
            tag: args.tag.clone(),
            include_historical: args.historical,
            limit: Some(args.limit),
            offset: args.offset,
        })
        .await
        .map_err(map_gateway_err)?;

    if json_mode {
        print_json(&resp).map_err(|err| MemoryError::Transport(err.to_string()))?;
        return Ok(());
    }

    println!(
        "{}",
        render_header(&format!("Memories ({} total)", resp.total), color)
    );
    let headers = ["ID", "Bank", "Kind", "Origin", "Active", "Content"];
    let rows: Vec<Vec<String>> = resp
        .memories
        .iter()
        .map(|m| {
            vec![
                m.id.clone(),
                m.bank.clone(),
                m.kind.to_string(),
                m.origin.to_string(),
                if m.is_active() { "yes" } else { "no" }.to_owned(),
                clip_text(&m.content, 64),
            ]
        })
        .collect();
    println!("{}", render_table(&headers, &rows, &[0, 1, 2, 3, 4], color));
    Ok(())
}

async fn run_inspect(
    client: &OMachineClient,
    args: &InspectArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let resp = client
        .memory_inspect(&MemoryInspectRequest {
            memory_id: args.memory_id.clone(),
        })
        .await
        .map_err(map_gateway_err)?;

    if json_mode {
        print_json(&resp).map_err(|err| MemoryError::Transport(err.to_string()))?;
        return Ok(());
    }

    let m = &resp.detail.memory;
    println!("{}", render_header(&format!("Memory {}", m.id), color));
    let rows = vec![
        ("Bank", m.bank.clone()),
        ("Kind", m.kind.to_string()),
        ("Origin", format!("{} ({})", m.origin, m.source_actor)),
        ("Active", m.is_active().to_string()),
        ("Tags", m.tags.join(", ")),
        ("Tape Ref", m.tape_ref().unwrap_or_else(|| "-".to_owned())),
        ("Entities", resp.detail.entities.len().to_string()),
        ("Edges", resp.detail.edges.len().to_string()),
        ("Evidence", resp.detail.evidence.len().to_string()),
        ("Content", m.content.clone()),
    ];
    println!("{}", render_kv_borderless(&rows, color, terminal_width()));
    Ok(())
}

async fn run_add(
    client: &OMachineClient,
    args: &AddArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let kind = MemoryKind::parse(&args.kind)?;
    let resp = client
        .memory_remember(&MemoryRememberRequest {
            content: args.content.clone(),
            bank: args.bank.clone(),
            kind,
            tags: args.tags.clone(),
            entities: args.entities.clone(),
            valid_from_ms: None,
            stream_key: None,
            start_event_id: None,
            end_event_id: None,
        })
        .await
        .map_err(map_gateway_err)?;

    if json_mode {
        print_json(&resp).map_err(|err| MemoryError::Transport(err.to_string()))?;
        return Ok(());
    }

    let verb = if resp.created { "Stored" } else { "Reinforced" };
    println!("{}", render_header("Memory Remembered", color));
    println!(
        "{verb} {} in [{}] ({} edges woven)",
        resp.memory.id, resp.memory.bank, resp.edges_created
    );
    Ok(())
}

async fn run_forget(
    client: &OMachineClient,
    args: &ForgetArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let resp = client
        .memory_forget(&MemoryForgetRequest {
            memory_id: args.memory_id.clone(),
            query: args.query.clone(),
            bank: args.bank.clone(),
            reason: args.reason.clone(),
        })
        .await
        .map_err(map_gateway_err)?;

    if json_mode {
        print_json(&resp).map_err(|err| MemoryError::Transport(err.to_string()))?;
        return Ok(());
    }

    println!("{}", render_header("Memory Forgotten", color));
    println!(
        "Invalidated {} in [{}] (valid_to_ms={})",
        resp.memory_id, resp.bank, resp.valid_to_ms
    );
    Ok(())
}

async fn run_acl(
    client: &OMachineClient,
    action: AclCommand,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    match action {
        AclCommand::Get { bot_id } => run_acl_get(client, bot_id, json_mode, color).await,
        AclCommand::Grant {
            bot_id,
            bank_pattern,
            perm,
        } => {
            let bot_id = parse_bot_id(bot_id)?;
            let permission = BankPermission::parse(&perm)?;
            let resp = client
                .memory_acl_set(&MemoryAclSetRequest {
                    bot_id,
                    grant: vec![BankAclGrantInput {
                        bank_pattern,
                        permission,
                    }],
                    revoke: Vec::new(),
                    replace_all: false,
                    source: Some("cli".to_owned()),
                })
                .await
                .map_err(map_gateway_err)?;
            print_acl_set_result(&resp, json_mode, color)
        }
        AclCommand::Revoke {
            bot_id,
            bank_pattern,
        } => {
            let bot_id = parse_bot_id(bot_id)?;
            let resp = client
                .memory_acl_set(&MemoryAclSetRequest {
                    bot_id,
                    grant: Vec::new(),
                    revoke: vec![bank_pattern],
                    replace_all: false,
                    source: Some("cli".to_owned()),
                })
                .await
                .map_err(map_gateway_err)?;
            print_acl_set_result(&resp, json_mode, color)
        }
        AclCommand::Set {
            bot_id,
            rules,
            replace,
        } => {
            let bot_id = parse_bot_id(bot_id)?;
            let mut grant = Vec::with_capacity(rules.len());
            for raw in rules {
                let Some((pattern, perm_str)) = raw.split_once('=') else {
                    return Err(MemoryError::InvalidArgument(format!(
                        "invalid --rule '{raw}' (expected '<pattern>=<read|write|read_write>')"
                    )));
                };
                grant.push(BankAclGrantInput {
                    bank_pattern: pattern.trim().to_owned(),
                    permission: BankPermission::parse(perm_str)?,
                });
            }
            let resp = client
                .memory_acl_set(&MemoryAclSetRequest {
                    bot_id,
                    grant,
                    revoke: Vec::new(),
                    replace_all: replace,
                    source: Some("cli".to_owned()),
                })
                .await
                .map_err(map_gateway_err)?;
            print_acl_set_result(&resp, json_mode, color)
        }
    }
}

async fn run_acl_get(
    client: &OMachineClient,
    bot_id: String,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let bot_id = parse_bot_id(bot_id)?;
    let resp = client
        .memory_acl_get(&MemoryAclGetRequest { bot_id })
        .await
        .map_err(map_gateway_err)?;
    if json_mode {
        print_json(&resp).map_err(|err| MemoryError::Transport(err.to_string()))?;
        return Ok(());
    }
    println!(
        "{}",
        render_header(&format!("Bot Memory ACL: {}", resp.bot_id), color)
    );
    let rows = vec![
        (
            "Owner",
            resp.bot_owner
                .as_ref()
                .map_or_else(|| "foreground/internal".to_owned(), ToString::to_string),
        ),
        ("Default-Deny", resp.default_deny.to_string()),
        ("Effective Read", resp.effective_read_patterns.join(", ")),
        ("Effective Write", resp.effective_write_patterns.join(", ")),
    ];
    println!("{}", render_kv_borderless(&rows, color, terminal_width()));
    if !resp.explicit_rules.is_empty() {
        let headers = ["Bank Pattern", "Permission", "Source"];
        let rule_rows: Vec<Vec<String>> = resp
            .explicit_rules
            .iter()
            .map(|r| {
                vec![
                    r.bank_pattern.clone(),
                    r.permission.to_string(),
                    r.source.clone(),
                ]
            })
            .collect();
        println!(
            "\n{}",
            render_table(&headers, &rule_rows, &[0, 1, 2], color)
        );
    }
    Ok(())
}

fn parse_bot_id(raw: String) -> Result<BotId> {
    BotId::new(raw).map_err(|err| MemoryError::InvalidArgument(err.to_string()))
}

fn print_acl_set_result(
    resp: &crate::contract::MemoryAclSetResponse,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    if json_mode {
        print_json(resp).map_err(|err| MemoryError::Transport(err.to_string()))?;
        return Ok(());
    }
    println!(
        "{}",
        render_header(&format!("Updated ACL: {}", resp.bot_id), color)
    );
    let headers = ["Bank Pattern", "Permission", "Source"];
    let rows: Vec<Vec<String>> = resp
        .explicit_rules
        .iter()
        .map(|r| {
            vec![
                r.bank_pattern.clone(),
                r.permission.to_string(),
                r.source.clone(),
            ]
        })
        .collect();
    println!("{}", render_table(&headers, &rows, &[0, 1, 2], color));
    Ok(())
}

async fn run_dream(
    client: &OMachineClient,
    args: &DreamArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let report = client
        .memory_dream(&MemoryDreamRequest {
            ingest: args.ingest,
            force_compile: args.force_compile,
        })
        .await
        .map_err(map_gateway_err)?;
    if json_mode {
        print_json(&report).map_err(|err| MemoryError::Transport(err.to_string()))?;
        return Ok(());
    }
    println!("{}", render_header("Memory Dream Completed", color));
    let rows = vec![
        ("Warm Ingested", report.ingested_warm.to_string()),
        (
            "Conflicts",
            format!(
                "{} evaluated, {} superseded",
                report.conflicts_evaluated, report.memories_superseded
            ),
        ),
        (
            "Consolidation",
            format!(
                "{} entities merged, {} observations created",
                report.entities_consolidated, report.observations_created
            ),
        ),
        (
            "Mental Models",
            format!(
                "{} compiled ({} slots updated, {} deleted)",
                report.models_recompiled, report.slots_updated, report.slots_deleted
            ),
        ),
        ("Elapsed", format!("{} ms", report.elapsed_ms)),
    ];
    println!("{}", render_kv_borderless(&rows, color, terminal_width()));
    Ok(())
}

async fn run_models(client: &OMachineClient, json_mode: bool, color: ColorMode) -> Result<()> {
    let resp = client.memory_models().await.map_err(map_gateway_err)?;
    if json_mode {
        print_json(&resp).map_err(|err| MemoryError::Transport(err.to_string()))?;
        return Ok(());
    }
    println!(
        "{}",
        render_header(
            &format!(
                "Mental Models ({} / {} B)",
                resp.total_slot_bytes, resp.max_slot_bytes
            ),
            color
        )
    );
    let headers = [
        "Slot",
        "Bank Pattern",
        "Exposure",
        "Dirty",
        "Bytes",
        "SHA-256",
    ];
    let rows: Vec<Vec<String>> = resp
        .models
        .iter()
        .map(|m| {
            let short_sha = if m.content_sha256.len() >= 12 {
                m.content_sha256[..12].to_owned()
            } else if m.content_sha256.is_empty() {
                "-".to_owned()
            } else {
                m.content_sha256.clone()
            };
            vec![
                format!("ext:memory:{}", m.slug),
                m.bank_pattern.clone(),
                format!("{:?}", m.exposure).to_ascii_lowercase(),
                if m.dirty { "yes" } else { "no" }.to_owned(),
                m.compiled_md.len().to_string(),
                short_sha,
            ]
        })
        .collect();
    println!("{}", render_table(&headers, &rows, &[0, 1, 2, 3, 4], color));
    for model in &resp.models {
        if !model.compiled_md.is_empty() {
            println!("\n--- ext:memory:{} ---\n{}", model.slug, model.compiled_md);
        }
    }
    Ok(())
}

async fn run_export(client: &OMachineClient, args: &ExportArgs, json_mode: bool) -> Result<()> {
    let resp = client
        .memory_export(&MemoryExportRequest {
            bank: args.bank.clone(),
            include_historical: args.historical,
            include_models: !args.no_models,
        })
        .await
        .map_err(map_gateway_err)?;
    if let Some(ref path) = args.output {
        std::fs::write(path, &resp.markdown)?;
    }
    if json_mode {
        print_json(&resp).map_err(|err| MemoryError::Transport(err.to_string()))?;
        return Ok(());
    }
    if let Some(ref path) = args.output {
        println!(
            "Exported {} active, {} historical memories and {} mental models to {}",
            resp.active_count,
            resp.historical_count,
            resp.models_count,
            path.display()
        );
    } else {
        print!("{}", resp.markdown);
    }
    Ok(())
}

async fn run_banks(client: &OMachineClient, json_mode: bool, color: ColorMode) -> Result<()> {
    let resp = client.memory_bank_list().await.map_err(map_gateway_err)?;
    if json_mode {
        print_json(&resp).map_err(|err| MemoryError::Transport(err.to_string()))?;
        return Ok(());
    }
    println!("{}", render_header("Memory Banks", color));
    let headers = ["Bank", "Active", "Historical"];
    let rows: Vec<Vec<String>> = resp
        .banks
        .iter()
        .map(|b| {
            vec![
                b.bank.clone(),
                b.active_count.to_string(),
                b.historical_count.to_string(),
            ]
        })
        .collect();
    println!("{}", render_table(&headers, &rows, &[0, 1, 2], color));
    Ok(())
}

fn map_gateway_err(err: GatewayError) -> MemoryError {
    match err {
        GatewayError::Unauthorized(msg) | GatewayError::Forbidden(msg) => {
            MemoryError::Unauthorized(msg)
        }
        GatewayError::InvalidArgument(msg) => MemoryError::InvalidArgument(msg),
        GatewayError::NotFound(msg) => MemoryError::NotFound(msg),
        GatewayError::Control { code, message, .. } => match code.as_str() {
            "not_found" => MemoryError::NotFound(message),
            "invalid_argument" => MemoryError::InvalidArgument(message),
            "unauthorized" | "forbidden" => MemoryError::Unauthorized(message),
            "storage_error" => MemoryError::Storage(message),
            "embedder_error" => MemoryError::Embedder(message),
            _ => MemoryError::Transport(format!("{code}: {message}")),
        },
        other => MemoryError::Transport(other.to_string()),
    }
}

fn fmt_provider_status(status: &ProviderStatus) -> String {
    match status {
        ProviderStatus::Unavailable { reason } => format!("unavailable: {reason}"),
        other => other.label().to_owned(),
    }
}

fn fmt_opt_f32(val: Option<f32>) -> String {
    val.map_or_else(|| "-".to_owned(), |v| format!("{v:.3}"))
}

fn clip_text(text: &str, max_chars: usize) -> String {
    let clean = text.replace('\n', " ");
    let mut chars = clean.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}
