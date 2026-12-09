// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Thin companion CLI (`om-workspace`) automatically dispatched by `om workspace ...`.

pub mod ui;

use std::io::{self, Read as _, Write as _};
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
use host::theme::{ColorMode, print_json, terminal_width};
use proto::{BlobId, BotId};
use sdk::cli::ExtensionCliTarget;

use crate::cli::ui::{
    render_workspace_fs_export, render_workspace_fs_list, render_workspace_fs_read,
    render_workspace_kill, render_workspace_list, render_workspace_proc_detail,
    render_workspace_proc_input, render_workspace_procs, render_workspace_remove,
    render_workspace_status, render_workspace_upsert,
};
use crate::client::WorkspaceControlClient;
use crate::contract::{
    DEFAULT_WORKSPACE_CONTROL_NAMESPACE, ProcessState, Result, WorkspaceError,
    WorkspaceFsExportBlobRequest, WorkspaceFsListRequest, WorkspaceFsReadRequest,
    WorkspaceKillRequest, WorkspaceListRequest, WorkspaceProcGetRequest, WorkspaceProcInputRequest,
    WorkspaceProcLogsRequest, WorkspaceProcsRequest, WorkspaceRemoveRequest,
    WorkspaceUpsertRequest,
};
use crate::env::{OMACHINE_WORKSPACE_CONTROL_NAMESPACE, detect_color_mode, is_json_env_set};

const FOLLOW_POLL_WAIT_MS: u64 = 5_000;

/// Top-level `om-workspace` companion CLI parser.
#[derive(Debug, Parser)]
#[command(
    name = "om-workspace",
    version,
    about = "Inspect and manage O-Machine logical workspaces, processes, logs, and files"
)]
pub struct WorkspaceCli {
    /// Server connection & output flags injected by `om workspace ...`.
    #[command(flatten)]
    pub target: ExtensionCliTarget,
    /// Target workspace Control Plane namespace (defaults to injected `OMACHINE_EXT_ID` or `"workspace"`).
    #[arg(long, global = true, env = OMACHINE_WORKSPACE_CONTROL_NAMESPACE)]
    pub namespace: Option<String>,
    /// Workspace operation to execute.
    #[command(subcommand)]
    pub command: WorkspaceCommand,
}

/// Supported subcommands under `om workspace`.
#[derive(Debug, Subcommand)]
pub enum WorkspaceCommand {
    /// Display logical workspaces, environment probes, OS sandbox report, limits, and process totals.
    Status,
    /// List all logical workspaces on this node (or inspect one by `workspace_id`).
    List(WorkspaceListArgs),
    /// Hot-register or update a logical workspace (`root` + optional `--extra-dir`).
    Add(WorkspaceAddArgs),
    /// Remove a non-default logical workspace from this node and cloud `StateStore`.
    Remove(WorkspaceRemoveArgs),
    /// List running and recently exited workspace processes.
    Procs(ProcsArgs),
    /// Inspect full details, full command, and recent output tail for a single process.
    Proc(ProcDetailArgs),
    /// Read or stream (`--follow`) stdout/stderr logs for a process without disturbing Bot cursors.
    Logs(LogsArgs),
    /// Write operator stdin text and/or send EOF to a running interactive process.
    Input(InputArgs),
    /// Terminate a specific workspace process, all processes for a bot, or all running processes.
    Kill(KillArgs),
    /// List files and directories inside a confined logical workspace.
    Ls(LsArgs),
    /// Preview bounded UTF-8 text contents of a confined workspace file.
    Read(ReadArgs),
    /// Export a confined workspace file to `BlobStore` (and optionally download it locally via `--out`).
    Export(ExportArgs),
}

/// CLI selector for process lifecycle state filtering.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ProcessStateArg {
    /// Currently running processes.
    Running,
    /// Processes that exited normally or with an exit code/signal.
    Exited,
    /// Processes explicitly terminated.
    Killed,
}

impl From<ProcessStateArg> for ProcessState {
    fn from(value: ProcessStateArg) -> Self {
        match value {
            ProcessStateArg::Running => Self::Running,
            ProcessStateArg::Exited => Self::Exited,
            ProcessStateArg::Killed => Self::Killed,
        }
    }
}

/// Arguments for `om workspace list [workspace_id]`.
#[derive(Debug, Args)]
pub struct WorkspaceListArgs {
    /// Optional exact logical `workspace_id` to inspect.
    pub workspace_id: Option<String>,
}

/// Arguments for `om workspace add <workspace_id> [root]`.
#[derive(Debug, Args)]
pub struct WorkspaceAddArgs {
    /// Logical workspace identifier (`default` or lowercase `[a-z0-9._-]`).
    pub workspace_id: String,
    /// Primary workspace root directory (required for non-default workspaces; omit for `default` to update metadata/extra dirs).
    pub root: Option<PathBuf>,
    /// Optional human-friendly display name.
    #[arg(long)]
    pub name: Option<String>,
    /// Additional accessible directories attached alongside `root` (repeatable).
    #[arg(long = "extra-dir")]
    pub extra_dirs: Vec<PathBuf>,
    /// Create missing `root` / `--extra-dir` directories automatically on the node.
    #[arg(long)]
    pub create: bool,
}

/// Arguments for `om workspace remove <workspace_id>`.
#[derive(Debug, Args)]
pub struct WorkspaceRemoveArgs {
    /// Logical workspace identifier to remove (removing `default` is forbidden).
    pub workspace_id: String,
    /// Terminate any running processes in this workspace before removing it.
    #[arg(long)]
    pub force: bool,
}

/// Arguments for `om workspace procs`.
#[derive(Debug, Args)]
pub struct ProcsArgs {
    /// Optional logical workspace filter (e.g. `default`, `o-machine`).
    #[arg(long)]
    pub workspace: Option<String>,
    /// Optional owning `BotId` filter.
    #[arg(long)]
    pub bot: Option<String>,
    /// Optional lifecycle state filter (`running`, `exited`, `killed`).
    #[arg(long, value_enum)]
    pub state: Option<ProcessStateArg>,
}

/// Arguments for `om workspace proc <proc_id>`.
#[derive(Debug, Args)]
pub struct ProcDetailArgs {
    /// Node-wide unique process identifier (e.g. `p1`).
    pub proc_id: String,
    /// Optional inline tail preview byte budget (`0` disables output preview).
    #[arg(long)]
    pub tail: Option<usize>,
}

/// Arguments for `om workspace logs <proc_id>`.
#[derive(Debug, Args)]
pub struct LogsArgs {
    /// Node-wide unique process identifier (e.g. `p1`).
    pub proc_id: String,
    /// Trailing byte window when `--offset` is not specified (default `16384`).
    #[arg(long)]
    pub tail: Option<usize>,
    /// Starting logical byte offset for cursor-based log pagination.
    #[arg(long)]
    pub offset: Option<u64>,
    /// Maximum bytes returned per chunk when reading from `--offset` (default `65536`).
    #[arg(long)]
    pub max_bytes: Option<usize>,
    /// Stream new output continuously until the process exits or Ctrl-C is pressed.
    #[arg(short = 'f', long)]
    pub follow: bool,
}

/// Arguments for `om workspace input <proc_id>`.
#[derive(Debug, Args)]
pub struct InputArgs {
    /// Node-wide unique running process identifier (e.g. `p1`).
    pub proc_id: String,
    /// UTF-8 text to write to stdin (use `--newline` to append `\n`).
    #[arg(long, conflicts_with = "stdin")]
    pub text: Option<String>,
    /// Append a trailing newline (`\n`) to `--text`.
    #[arg(long, requires = "text")]
    pub newline: bool,
    /// Read UTF-8 input bytes from local standard input.
    #[arg(long, conflicts_with = "text")]
    pub stdin: bool,
    /// Close the process's stdin pipe (send EOF) after writing input.
    #[arg(long)]
    pub eof: bool,
}

/// Arguments for `om workspace kill`.
#[derive(Debug, Args)]
pub struct KillArgs {
    /// Process identifier to terminate (e.g. `p1`).
    pub proc_id: Option<String>,
    /// Optional logical workspace filter.
    #[arg(long)]
    pub workspace: Option<String>,
    /// Terminate all running processes owned by the given `BotId`.
    #[arg(long)]
    pub bot: Option<String>,
    /// Terminate every currently running process matching `--workspace` (or node-wide).
    #[arg(long)]
    pub all: bool,
}

/// Arguments for `om workspace ls`.
#[derive(Debug, Args)]
pub struct LsArgs {
    /// Optional directory path (relative to workspace root or absolute inside workspace; defaults to `.`).
    pub path: Option<String>,
    /// Target logical workspace (defaults to `default`).
    #[arg(long)]
    pub workspace: Option<String>,
    /// Recursively list subdirectories.
    #[arg(short = 'r', long)]
    pub recursive: bool,
    /// Maximum traversal depth for recursive listing (hard cap `8`).
    #[arg(long)]
    pub max_depth: Option<usize>,
    /// Include hidden dot-prefixed entries.
    #[arg(short = 'a', long = "all")]
    pub include_hidden: bool,
    /// Maximum entries returned (default `200`, hard cap `1000`).
    #[arg(long)]
    pub limit: Option<usize>,
}

/// Arguments for `om workspace read`.
#[derive(Debug, Args)]
pub struct ReadArgs {
    /// File path (relative to workspace root or absolute inside workspace).
    pub path: String,
    /// Target logical workspace (defaults to `default`).
    #[arg(long)]
    pub workspace: Option<String>,
    /// Starting byte offset (default `0`).
    #[arg(long, default_value_t = 0)]
    pub offset: u64,
    /// Maximum UTF-8 bytes returned (default `65536`, hard cap `262144`).
    #[arg(long)]
    pub max_bytes: Option<usize>,
}

/// Arguments for `om workspace export`.
#[derive(Debug, Args)]
pub struct ExportArgs {
    /// File path (relative to workspace root or absolute inside workspace) to export into `BlobStore`.
    pub path: String,
    /// Target logical workspace (defaults to `default`).
    #[arg(long)]
    pub workspace: Option<String>,
    /// Optional explicit MIME type override.
    #[arg(long)]
    pub mime: Option<String>,
    /// Optional filename metadata recorded on the blob.
    #[arg(long)]
    pub name: Option<String>,
    /// Optional local output path to immediately download the exported blob onto disk.
    #[arg(short = 'o', long = "out")]
    pub out: Option<PathBuf>,
}

/// Executes a parsed [`WorkspaceCli`] command against the connected O-Machine server.
pub async fn dispatch(cli: WorkspaceCli) -> Result<()> {
    let json_mode = cli.target.is_json(is_json_env_set());
    let color = detect_color_mode();
    let client = cli
        .target
        .build_client()
        .map_err(WorkspaceError::Transport)?;
    let namespace = cli.target.resolve_control_namespace(
        cli.namespace.as_deref(),
        DEFAULT_WORKSPACE_CONTROL_NAMESPACE,
    );
    let workspace = WorkspaceControlClient::new(&client, namespace)
        .map_err(|err| WorkspaceError::InvalidArgument(err.to_string()))?;

    match cli.command {
        WorkspaceCommand::Status => run_status(&workspace, json_mode, color).await,
        WorkspaceCommand::List(args) => run_list(&workspace, &args, json_mode, color).await,
        WorkspaceCommand::Add(args) => run_add(&workspace, &args, json_mode, color).await,
        WorkspaceCommand::Remove(args) => run_remove(&workspace, &args, json_mode, color).await,
        WorkspaceCommand::Procs(args) => run_procs(&workspace, &args, json_mode, color).await,
        WorkspaceCommand::Proc(args) => run_proc_detail(&workspace, &args, json_mode, color).await,
        WorkspaceCommand::Logs(args) => run_logs(&workspace, &args, json_mode).await,
        WorkspaceCommand::Input(args) => run_input(&workspace, &args, json_mode, color).await,
        WorkspaceCommand::Kill(args) => run_kill(&workspace, &args, json_mode, color).await,
        WorkspaceCommand::Ls(args) => run_ls(&workspace, &args, json_mode, color).await,
        WorkspaceCommand::Read(args) => run_read(&workspace, &args, json_mode, color).await,
        WorkspaceCommand::Export(args) => run_export(&workspace, &args, json_mode, color).await,
    }
}

async fn run_status(
    workspace: &WorkspaceControlClient<'_>,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let report = workspace
        .status()
        .await
        .map_err(|err| WorkspaceError::Transport(err.to_string()))?;
    if json_mode {
        print_json(&report).map_err(|err| WorkspaceError::Transport(err.to_string()))?;
        return Ok(());
    }
    println!(
        "{}",
        render_workspace_status(&report, color, terminal_width())
    );
    Ok(())
}

async fn run_list(
    workspace: &WorkspaceControlClient<'_>,
    args: &WorkspaceListArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let req = WorkspaceListRequest {
        workspace_id: args.workspace_id.clone(),
    };
    let report = workspace
        .workspace_list(&req)
        .await
        .map_err(|err| WorkspaceError::Transport(err.to_string()))?;
    if json_mode {
        print_json(&report).map_err(|err| WorkspaceError::Transport(err.to_string()))?;
        return Ok(());
    }
    println!(
        "{}",
        render_workspace_list(&report.workspaces, color, terminal_width())
    );
    Ok(())
}

async fn run_add(
    workspace: &WorkspaceControlClient<'_>,
    args: &WorkspaceAddArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let req = WorkspaceUpsertRequest {
        workspace_id: args.workspace_id.clone(),
        name: args.name.clone(),
        root: args.root.clone(),
        extra_dirs: args.extra_dirs.clone(),
        create_if_missing: args.create,
    };
    let res = workspace
        .workspace_upsert(&req)
        .await
        .map_err(|err| WorkspaceError::Transport(err.to_string()))?;
    if json_mode {
        print_json(&res).map_err(|err| WorkspaceError::Transport(err.to_string()))?;
        return Ok(());
    }
    println!("{}", render_workspace_upsert(&res, color, terminal_width()));
    Ok(())
}

async fn run_remove(
    workspace: &WorkspaceControlClient<'_>,
    args: &WorkspaceRemoveArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let req = WorkspaceRemoveRequest {
        workspace_id: args.workspace_id.clone(),
        force: args.force,
    };
    let res = workspace
        .workspace_remove(&req)
        .await
        .map_err(|err| WorkspaceError::Transport(err.to_string()))?;
    if json_mode {
        print_json(&res).map_err(|err| WorkspaceError::Transport(err.to_string()))?;
        return Ok(());
    }
    println!("{}", render_workspace_remove(&res, color));
    Ok(())
}

async fn run_procs(
    workspace: &WorkspaceControlClient<'_>,
    args: &ProcsArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let bot_id = parse_optional_bot_id(args.bot.as_deref())?;
    let req = WorkspaceProcsRequest {
        workspace_id: args.workspace.clone(),
        bot_id,
        state: args.state.map(Into::into),
    };
    let report = workspace
        .procs(&req)
        .await
        .map_err(|err| WorkspaceError::Transport(err.to_string()))?;
    if json_mode {
        print_json(&report).map_err(|err| WorkspaceError::Transport(err.to_string()))?;
        return Ok(());
    }
    println!(
        "{}",
        render_workspace_procs(&report.procs, color, terminal_width())
    );
    Ok(())
}

async fn run_proc_detail(
    workspace: &WorkspaceControlClient<'_>,
    args: &ProcDetailArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let req = WorkspaceProcGetRequest {
        proc_id: args.proc_id.clone(),
        tail_bytes: args.tail,
    };
    let detail = workspace
        .proc_get(&req)
        .await
        .map_err(|err| WorkspaceError::Transport(err.to_string()))?;
    if json_mode {
        print_json(&detail).map_err(|err| WorkspaceError::Transport(err.to_string()))?;
        return Ok(());
    }
    println!(
        "{}",
        render_workspace_proc_detail(&detail, color, terminal_width())
    );
    Ok(())
}

async fn run_logs(
    workspace: &WorkspaceControlClient<'_>,
    args: &LogsArgs,
    json_mode: bool,
) -> Result<()> {
    let initial_req = WorkspaceProcLogsRequest {
        proc_id: args.proc_id.clone(),
        offset: args.offset,
        tail_bytes: args.tail,
        max_bytes: args.max_bytes,
        wait_ms: None,
    };
    let first = workspace
        .proc_logs(&initial_req)
        .await
        .map_err(|err| WorkspaceError::Transport(err.to_string()))?;

    if !args.follow {
        if json_mode {
            print_json(&first).map_err(|err| WorkspaceError::Transport(err.to_string()))?;
        } else if !first.output.is_empty() {
            print!("{}", first.output);
            if !first.output.ends_with('\n') {
                println!();
            }
        }
        return Ok(());
    }

    emit_log_chunk(&first, json_mode)?;
    if first.eof {
        return Ok(());
    }

    let mut cursor = first.next_offset;
    loop {
        let req = WorkspaceProcLogsRequest {
            proc_id: args.proc_id.clone(),
            offset: Some(cursor),
            tail_bytes: None,
            max_bytes: args.max_bytes,
            wait_ms: Some(FOLLOW_POLL_WAIT_MS),
        };
        let chunk = tokio::select! {
            _ = tokio::signal::ctrl_c() => return Ok(()),
            res = workspace.proc_logs(&req) => {
                res.map_err(|err| WorkspaceError::Transport(err.to_string()))?
            }
        };
        if !chunk.output.is_empty() || chunk.skipped_bytes > 0 {
            emit_log_chunk(&chunk, json_mode)?;
        }
        cursor = chunk.next_offset;
        if chunk.eof {
            return Ok(());
        }
    }
}

fn emit_log_chunk(
    chunk: &crate::contract::WorkspaceProcLogsResponse,
    json_mode: bool,
) -> Result<()> {
    if json_mode {
        let line = serde_json::to_string(chunk)
            .map_err(|err| WorkspaceError::Transport(err.to_string()))?;
        println!("{line}");
        return Ok(());
    }
    if !chunk.output.is_empty() {
        let mut stdout = io::stdout().lock();
        let _ = stdout.write_all(chunk.output.as_bytes());
        let _ = stdout.flush();
    }
    Ok(())
}

async fn run_input(
    workspace: &WorkspaceControlClient<'_>,
    args: &InputArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let input = if args.stdin {
        let mut buf = String::new();
        io::stdin().lock().read_to_string(&mut buf).map_err(|err| {
            WorkspaceError::InvalidArgument(format!("failed reading stdin: {err}"))
        })?;
        Some(buf)
    } else if let Some(ref text) = args.text {
        let mut owned = text.clone();
        if args.newline {
            owned.push('\n');
        }
        Some(owned)
    } else {
        None
    };

    if input.is_none() && !args.eof {
        return Err(WorkspaceError::InvalidArgument(
            "specify --text <str>, --stdin, and/or --eof".to_owned(),
        ));
    }

    let req = WorkspaceProcInputRequest {
        proc_id: args.proc_id.clone(),
        input,
        eof: args.eof,
    };
    let receipt = workspace
        .proc_input(&req)
        .await
        .map_err(|err| WorkspaceError::Transport(err.to_string()))?;
    if json_mode {
        print_json(&receipt).map_err(|err| WorkspaceError::Transport(err.to_string()))?;
        return Ok(());
    }
    println!("{}", render_workspace_proc_input(&receipt, color));
    Ok(())
}

async fn run_kill(
    workspace: &WorkspaceControlClient<'_>,
    args: &KillArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let bot_id = parse_optional_bot_id(args.bot.as_deref())?;
    if !args.all && args.proc_id.is_none() && bot_id.is_none() {
        return Err(WorkspaceError::InvalidArgument(
            "specify a <proc_id>, pass --bot <bot_id>, or pass --all".to_owned(),
        ));
    }
    let req = WorkspaceKillRequest {
        workspace_id: args.workspace.clone(),
        proc_id: args.proc_id.clone(),
        bot_id,
        all: args.all,
    };
    let report = workspace
        .kill(&req)
        .await
        .map_err(|err| WorkspaceError::Transport(err.to_string()))?;
    if json_mode {
        print_json(&report).map_err(|err| WorkspaceError::Transport(err.to_string()))?;
        return Ok(());
    }
    println!("{}", render_workspace_kill(&report, color));
    Ok(())
}

async fn run_ls(
    workspace: &WorkspaceControlClient<'_>,
    args: &LsArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let req = WorkspaceFsListRequest {
        workspace_id: args.workspace.clone(),
        path: args.path.clone(),
        recursive: args.recursive,
        max_depth: args.max_depth,
        include_hidden: args.include_hidden,
        limit: args.limit,
    };
    let report = workspace
        .fs_list(&req)
        .await
        .map_err(|err| WorkspaceError::Transport(err.to_string()))?;
    if json_mode {
        print_json(&report).map_err(|err| WorkspaceError::Transport(err.to_string()))?;
        return Ok(());
    }
    println!(
        "{}",
        render_workspace_fs_list(&report, color, terminal_width())
    );
    Ok(())
}

async fn run_read(
    workspace: &WorkspaceControlClient<'_>,
    args: &ReadArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let req = WorkspaceFsReadRequest {
        workspace_id: args.workspace.clone(),
        path: args.path.clone(),
        offset_bytes: args.offset,
        max_bytes: args.max_bytes,
    };
    let report = workspace
        .fs_read(&req)
        .await
        .map_err(|err| WorkspaceError::Transport(err.to_string()))?;
    if json_mode {
        print_json(&report).map_err(|err| WorkspaceError::Transport(err.to_string()))?;
        return Ok(());
    }
    println!("{}", render_workspace_fs_read(&report, color));
    Ok(())
}

async fn run_export(
    workspace: &WorkspaceControlClient<'_>,
    args: &ExportArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let req = WorkspaceFsExportBlobRequest {
        workspace_id: args.workspace.clone(),
        path: args.path.clone(),
        mime: args.mime.clone(),
        name: args.name.clone(),
    };
    let receipt = workspace
        .fs_export_blob(&req)
        .await
        .map_err(|err| WorkspaceError::Transport(err.to_string()))?;

    let saved_path = if let Some(dest) = &args.out {
        let blob_id = BlobId::new(&receipt.blob_id)
            .map_err(|err| WorkspaceError::Transport(format!("invalid blob_id receipt: {err}")))?;
        let downloaded = workspace
            .client()
            .blobs()
            .download(&blob_id)
            .await
            .map_err(|err| WorkspaceError::Transport(err.to_string()))?;
        if let Some(parent) = dest.parent()
            && !parent.as_os_str().is_empty()
        {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::write(dest, &downloaded.bytes).await?;
        Some(dest.display().to_string())
    } else {
        None
    };

    if json_mode {
        print_json(&receipt).map_err(|err| WorkspaceError::Transport(err.to_string()))?;
        return Ok(());
    }
    println!(
        "{}",
        render_workspace_fs_export(&receipt, saved_path.as_deref(), color)
    );
    Ok(())
}

fn parse_optional_bot_id(raw: Option<&str>) -> Result<Option<BotId>> {
    raw.map(|s| {
        BotId::new(s.trim())
            .map_err(|err| WorkspaceError::InvalidArgument(format!("invalid --bot id: {err}")))
    })
    .transpose()
}
