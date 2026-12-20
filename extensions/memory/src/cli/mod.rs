// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Companion CLI (`om-memory`) automatically dispatched by `om memory ...`.

pub mod ui;

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
use host::theme::{ColorMode, print_json, terminal_width};
use proto::{BotId, ContactRelationship, MachineId};
use sdk::cli::ExtensionCliTarget;
use sdk::{GatewayError, OMachineClient};

use crate::client::MemoryControlClient as _;
use crate::contract::{
    BankAclGrantInput, BankPermission, ContactMemoryGrantInput, ContactMemoryGrantsGetRequest,
    ContactMemoryGrantsSetRequest, EdgeKind, MemoryAclGetRequest, MemoryAclSetRequest,
    MemoryDreamRequest, MemoryEntityListRequest, MemoryEpisodeListRequest, MemoryError,
    MemoryExportRequest, MemoryForgetRequest, MemoryGraphRequest, MemoryInspectRequest, MemoryKind,
    MemoryListRequest, MemoryRememberRequest, MemorySearchRequest, Result,
};
use crate::env::{detect_color_mode, is_json_env_set};

/// Top-level `om-memory` companion CLI parser.
#[derive(Debug, Parser)]
#[command(
    name = "om-memory",
    version,
    about = "Inspect, visualize, search, explain, and govern O-Machine cognitive long-term memory"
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
    /// Manage owner-approved exact Memory banks exposed to Contact Bots.
    Contact {
        /// Contact grant operation.
        #[command(subcommand)]
        action: ContactMemoryCommand,
    },
    /// List all distinct hierarchical memory banks and active/historical counts.
    Banks,
    /// Run immediate Cold Path sleep-time consolidation (`memory.dream`).
    Dream(DreamArgs),
    /// Inspect standing compiled mental models and `StaticSlot` byte utilization.
    Models,
    /// Export standing mental models and memories as Markdown.
    Export(ExportArgs),
    /// List canonical entities and aliases linked to memories.
    Entities(EntitiesArgs),
    /// List tape-anchored L2 episodes across Foreground and Bot timelines.
    Episodes(EpisodesArgs),
    /// Visualize the associative memory graph as an adjacency tree, Mermaid flowchart, or Graphviz DOT.
    Graph(GraphArgs),
}

/// Output format for `om memory graph`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum GraphFormat {
    /// Human-readable overview card + bank-grouped Unicode box-drawing adjacency trees.
    Tree,
    /// Mermaid `flowchart LR` grouped by bank `subgraph`s.
    Mermaid,
    /// Graphviz `digraph memory_graph` ready to pipe into `dot -Tsvg`.
    Dot,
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

/// Arguments for `om memory entities`.
#[derive(Debug, Args)]
pub struct EntitiesArgs {
    /// Optional bank path or `<prefix>/*` pattern restricting linked memories.
    #[arg(long)]
    pub bank: Option<String>,
    /// Optional entity kind filter (e.g. `person`, `project`, `tool`).
    #[arg(long)]
    pub kind: Option<String>,
    /// Optional case-insensitive substring matching canonical name or alias.
    #[arg(long)]
    pub query: Option<String>,
    /// Include entities linked only to historical (superseded/forgotten) memories.
    #[arg(long)]
    pub all: bool,
    /// Page size (`1..=200`, default `50`).
    #[arg(long, default_value_t = 50)]
    pub limit: usize,
    /// Pagination offset.
    #[arg(long, default_value_t = 0)]
    pub offset: usize,
}

/// Arguments for `om memory episodes`.
#[derive(Debug, Args)]
pub struct EpisodesArgs {
    /// Optional exact stream key filter (`foreground` or `bot:<id>`).
    #[arg(long)]
    pub stream: Option<String>,
    /// Optional specialist Bot ID shorthand (resolves to `bot:<id>`).
    #[arg(long)]
    pub bot: Option<String>,
    /// Optional episode status filter (e.g. `active`, `archived`).
    #[arg(long)]
    pub status: Option<String>,
    /// Page size (`1..=200`, default `50`).
    #[arg(long, default_value_t = 50)]
    pub limit: usize,
    /// Pagination offset.
    #[arg(long, default_value_t = 0)]
    pub offset: usize,
}

/// Arguments for `om memory graph`.
#[derive(Debug, Args)]
pub struct GraphArgs {
    /// Optional bank path or `<prefix>/*` pattern restricting returned nodes.
    #[arg(long)]
    pub bank: Option<String>,
    /// Optional epistemic kind (`world`, `experience`, `observation`).
    #[arg(long)]
    pub kind: Option<String>,
    /// Optional edge family filter (`entity`, `temporal`, `semantic`, `causal`, `derived`, `supersedes`; repeatable).
    #[arg(long = "edge-kind")]
    pub edge_kinds: Vec<String>,
    /// Include superseded/forgotten historical memories and `supersedes` edges.
    #[arg(long)]
    pub historical: bool,
    /// Maximum memory nodes returned (`1..=500`, default `120`).
    #[arg(long, default_value_t = 120)]
    pub max_nodes: usize,
    /// Output rendering format (`tree`, `mermaid`, `dot`).
    #[arg(long, value_enum, default_value_t = GraphFormat::Tree)]
    pub format: GraphFormat,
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

/// Subcommands under `om memory contact`.
#[derive(Debug, Subcommand)]
pub enum ContactMemoryCommand {
    /// List this peer's exact local Memory grants.
    List {
        /// Verified peer `MachineId` from `om contact list`.
        peer_machine_id: String,
    },
    /// Grant one exact local bank to this peer.
    Grant {
        /// Verified peer `MachineId` from `om contact list`.
        peer_machine_id: String,
        /// Exact local Memory bank path, without wildcards.
        bank: String,
        /// Lowest receiver-assigned relationship level allowed to use the bank.
        #[arg(long, value_enum, default_value = "friend")]
        available_from_relationship: ContactMemoryGrantLevel,
    },
    /// Revoke one exact local bank grant from this peer.
    Revoke {
        /// Verified peer `MachineId` from `om contact list`.
        peer_machine_id: String,
        /// Exact local Memory bank path to revoke.
        bank: String,
    },
}

/// Contact relationship ceiling for an owner-managed Memory bank grant.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum ContactMemoryGrantLevel {
    /// Available to friend and family contacts after Contact consent is enabled.
    #[default]
    Friend,
    /// Available only to family contacts after Contact consent is enabled.
    Family,
}

impl From<ContactMemoryGrantLevel> for ContactRelationship {
    fn from(value: ContactMemoryGrantLevel) -> Self {
        match value {
            ContactMemoryGrantLevel::Friend => Self::Friend,
            ContactMemoryGrantLevel::Family => Self::Family,
        }
    }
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
        MemoryCommand::Contact { action } => {
            run_contact_memory(&client, action, json_mode, color).await
        }
        MemoryCommand::Banks => run_banks(&client, json_mode, color).await,
        MemoryCommand::Dream(args) => run_dream(&client, &args, json_mode, color).await,
        MemoryCommand::Models => run_models(&client, json_mode, color).await,
        MemoryCommand::Export(args) => run_export(&client, &args, json_mode, color).await,
        MemoryCommand::Entities(args) => run_entities(&client, &args, json_mode, color).await,
        MemoryCommand::Episodes(args) => run_episodes(&client, &args, json_mode, color).await,
        MemoryCommand::Graph(args) => run_graph(&client, &args, json_mode, color).await,
    }
}

async fn run_status(client: &OMachineClient, json_mode: bool, color: ColorMode) -> Result<()> {
    let report = client.memory_status().await.map_err(map_gateway_err)?;
    if json_mode {
        return emit_json(&report);
    }
    println!("{}", ui::render_status(&report, color, terminal_width()));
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
        .map(|raw| parse_bot_id(raw.to_owned()))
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
        return emit_json(&resp);
    }
    println!(
        "{}",
        ui::render_search(&resp, explain, color, terminal_width())
    );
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
        return emit_json(&resp);
    }
    println!(
        "{}",
        ui::render_list(&resp, args.offset, color, terminal_width())
    );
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
        return emit_json(&resp);
    }
    println!(
        "{}",
        ui::render_inspect(&resp.detail, color, terminal_width())
    );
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
        return emit_json(&resp);
    }
    println!("{}", ui::render_add_result(&resp, color, terminal_width()));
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
        return emit_json(&resp);
    }
    println!(
        "{}",
        ui::render_forget_result(&resp, color, terminal_width())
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
        AclCommand::Get { bot_id } => {
            let bot_id = parse_bot_id(bot_id)?;
            let resp = client
                .memory_acl_get(&MemoryAclGetRequest { bot_id })
                .await
                .map_err(map_gateway_err)?;
            if json_mode {
                return emit_json(&resp);
            }
            println!("{}", ui::render_acl_get(&resp, color, terminal_width()));
            Ok(())
        }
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
            emit_acl_set(&resp, json_mode, color)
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
            emit_acl_set(&resp, json_mode, color)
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
            emit_acl_set(&resp, json_mode, color)
        }
    }
}

async fn run_banks(client: &OMachineClient, json_mode: bool, color: ColorMode) -> Result<()> {
    let resp = client.memory_bank_list().await.map_err(map_gateway_err)?;
    if json_mode {
        return emit_json(&resp);
    }
    println!("{}", ui::render_banks(&resp, color, terminal_width()));
    Ok(())
}

async fn run_contact_memory(
    client: &OMachineClient,
    action: ContactMemoryCommand,
    json_mode: bool,
    _color: ColorMode,
) -> Result<()> {
    let response = match action {
        ContactMemoryCommand::List { peer_machine_id } => {
            let peer_machine_id = parse_machine_id(&peer_machine_id)?;
            client
                .memory_contact_grants_get(&ContactMemoryGrantsGetRequest { peer_machine_id })
                .await
                .map_err(map_gateway_err)?
        }
        ContactMemoryCommand::Grant {
            peer_machine_id,
            bank,
            available_from_relationship,
        } => {
            let peer_machine_id = parse_machine_id(&peer_machine_id)?;
            client
                .memory_contact_grants_set(&ContactMemoryGrantsSetRequest {
                    peer_machine_id,
                    grant: vec![ContactMemoryGrantInput {
                        bank,
                        available_from_relationship: available_from_relationship.into(),
                    }],
                    revoke: Vec::new(),
                    replace_all: false,
                })
                .await
                .map_err(map_gateway_err)?
        }
        ContactMemoryCommand::Revoke {
            peer_machine_id,
            bank,
        } => {
            let peer_machine_id = parse_machine_id(&peer_machine_id)?;
            client
                .memory_contact_grants_set(&ContactMemoryGrantsSetRequest {
                    peer_machine_id,
                    grant: Vec::new(),
                    revoke: vec![bank],
                    replace_all: false,
                })
                .await
                .map_err(map_gateway_err)?
        }
    };

    if json_mode {
        return emit_json(&response);
    }
    println!(
        "Owner-managed local Memory grants for {}:",
        response.peer_machine_id
    );
    if response.grants.is_empty() {
        println!("(none)");
    } else {
        for grant in response.grants {
            let level = match grant.available_from_relationship {
                ContactRelationship::Friend => "friend",
                ContactRelationship::Family => "family",
                ContactRelationship::Stranger => "stranger (invalid)",
            };
            println!("- {} (available from {level})", grant.bank);
        }
    }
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
        return emit_json(&report);
    }
    println!(
        "{}",
        ui::render_dream_report(&report, color, terminal_width())
    );
    Ok(())
}

async fn run_models(client: &OMachineClient, json_mode: bool, color: ColorMode) -> Result<()> {
    let resp = client.memory_models().await.map_err(map_gateway_err)?;
    if json_mode {
        return emit_json(&resp);
    }
    println!("{}", ui::render_models(&resp, color, terminal_width()));
    Ok(())
}

async fn run_export(
    client: &OMachineClient,
    args: &ExportArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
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
        return emit_json(&resp);
    }
    if let Some(ref path) = args.output {
        println!(
            "{}",
            ui::render_export_saved(&resp, path, color, terminal_width())
        );
    } else {
        print!("{}", resp.markdown);
    }
    Ok(())
}

async fn run_entities(
    client: &OMachineClient,
    args: &EntitiesArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let resp = client
        .memory_entity_list(&MemoryEntityListRequest {
            bank: args.bank.clone(),
            kind: args.kind.clone(),
            query: args.query.clone(),
            active_only: !args.all,
            limit: Some(args.limit),
            offset: args.offset,
        })
        .await
        .map_err(map_gateway_err)?;
    if json_mode {
        return emit_json(&resp);
    }
    println!(
        "{}",
        ui::render_entities(&resp, args.offset, color, terminal_width())
    );
    Ok(())
}

async fn run_episodes(
    client: &OMachineClient,
    args: &EpisodesArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let bot_id = args
        .bot
        .as_deref()
        .map(|raw| parse_bot_id(raw.to_owned()))
        .transpose()?;
    let resp = client
        .memory_episode_list(&MemoryEpisodeListRequest {
            stream_key: args.stream.clone(),
            bot_id,
            status: args.status.clone(),
            since_ms: None,
            until_ms: None,
            limit: Some(args.limit),
            offset: args.offset,
        })
        .await
        .map_err(map_gateway_err)?;
    if json_mode {
        return emit_json(&resp);
    }
    println!(
        "{}",
        ui::render_episodes(&resp, args.offset, color, terminal_width())
    );
    Ok(())
}

async fn run_graph(
    client: &OMachineClient,
    args: &GraphArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let kind = args.kind.as_deref().map(MemoryKind::parse).transpose()?;
    let mut edge_kinds = Vec::with_capacity(args.edge_kinds.len());
    for raw in &args.edge_kinds {
        edge_kinds.push(EdgeKind::parse(raw)?);
    }
    let resp = client
        .memory_graph(&MemoryGraphRequest {
            bank: args.bank.clone(),
            kind,
            edge_kinds,
            since_ms: None,
            until_ms: None,
            include_historical: args.historical,
            max_nodes: Some(args.max_nodes),
        })
        .await
        .map_err(map_gateway_err)?;
    if json_mode {
        return emit_json(&resp);
    }
    match args.format {
        GraphFormat::Tree => println!("{}", ui::render_graph_tree(&resp, color, terminal_width())),
        GraphFormat::Mermaid => print!("{}", ui::render_graph_mermaid(&resp)),
        GraphFormat::Dot => print!("{}", ui::render_graph_dot(&resp)),
    }
    Ok(())
}

fn emit_acl_set(
    resp: &crate::contract::MemoryAclSetResponse,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    if json_mode {
        return emit_json(resp);
    }
    println!("{}", ui::render_acl_set(resp, color, terminal_width()));
    Ok(())
}

fn emit_json<T: serde::Serialize>(val: &T) -> Result<()> {
    print_json(val).map_err(|err| MemoryError::Transport(err.to_string()))
}

fn parse_bot_id(raw: String) -> Result<BotId> {
    BotId::new(raw).map_err(|err| MemoryError::InvalidArgument(err.to_string()))
}

fn parse_machine_id(raw: &str) -> Result<MachineId> {
    MachineId::new(raw.trim()).map_err(|err| MemoryError::InvalidArgument(err.to_string()))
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
