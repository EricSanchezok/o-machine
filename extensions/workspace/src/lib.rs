// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! First-party hot-pluggable multi-workspace execution and binary blob-bridging extension for
//! O-Machine (`om-ext-workspace`), built exclusively on [`sdk`] and [`host`] with zero direct
//! dependency on `kernel` or `gateway`.
//!
//! Delivered as two decoupled out-of-process binaries:
//! - `oms-ext-workspace` (`host` feature): Cloud Linux Sidecar / supervised extension daemon
//!   serving a single fixed `"ws"` Bot capability group (`exec`, `proc`, `pull_blob`, `push_blob`,
//!   `install_skill`, `delete_skill`), `BeforeInfer` `<workspace_context>` injection,
//!   `BotStatus::Closed` process reaping, and `<ns>.*` Control Plane RPCs.
//! - `om-workspace` (`client` feature): companion CLI automatically dispatched by `om workspace ...`.

pub mod config;
pub mod contract;
pub mod env;

#[cfg(feature = "client")]
pub mod cli;
#[cfg(feature = "client")]
pub mod client;

#[cfg(feature = "host")]
pub mod blob_bridge;
#[cfg(feature = "host")]
pub mod call_bridge;
#[cfg(feature = "host")]
pub mod call_cli;
#[cfg(feature = "host")]
mod handler;
#[cfg(feature = "host")]
pub mod network;
#[cfg(feature = "host")]
pub mod path;
#[cfg(feature = "host")]
pub mod platform;
#[cfg(feature = "host")]
pub mod probe;
#[cfg(feature = "host")]
pub mod proc_manager;
#[cfg(feature = "host")]
pub mod skill_sync;
#[cfg(feature = "host")]
pub mod skill_tools;
#[cfg(feature = "host")]
pub mod spool;

#[cfg(feature = "host")]
pub use blob_bridge::{
    PullBlobRequest, PullBlobResponse, PushBlobOutput, PushBlobRequest, PushBlobResponse,
    detect_mime, pull_blob, push_blob,
};
#[cfg(feature = "host")]
pub use call_bridge::{
    BridgeBlobFileArg, BridgeCapabilityItem, BridgeErrorBody, BridgeInvokeRequest,
    BridgeInvokeResponse, BridgeListResponse, BridgeNotifyRequest, BridgeNotifyResponse,
    BridgeSavedBlob, CallBridge, CallSessionLease, MaterializedCallBin, materialize_om_call_bin,
};
#[cfg(feature = "client")]
pub use client::WorkspaceControlClient;
pub use config::{
    MAX_CONFIG_CONCURRENT_PROCS, MAX_CONFIG_EXITED_RETAINED, MAX_CONFIG_TTL_SECS,
    MAX_DEFAULT_YIELD_MS, MIN_DEFAULT_YIELD_MS, WorkspaceRuntimeConfig,
};
pub use contract::{
    CONFIG_KEY_ALLOW_SKILL_WRITE, CONFIG_KEY_DEFAULT_YIELD_MS, CONFIG_KEY_EXITED_TTL_SECS,
    CONFIG_KEY_MAX_CONCURRENT_PROCS, CONFIG_KEY_MAX_EXITED_RETAINED,
    CONFIG_KEY_MAX_PROC_LIFETIME_SECS, CONFIG_KEY_MIRROR_MODE, CONFIG_KEY_REAP_ON_BOT_CLOSE,
    CONFIG_KEY_SANDBOX_MODE, CONTROL_FS_EXPORT_BLOB, CONTROL_FS_LIST, CONTROL_FS_READ,
    CONTROL_KILL, CONTROL_PROC_GET, CONTROL_PROC_INPUT, CONTROL_PROC_LOGS, CONTROL_PROCS,
    CONTROL_STATUS, CONTROL_TEST_CONFIG, CONTROL_WORKSPACE_LIST, CONTROL_WORKSPACE_REMOVE,
    CONTROL_WORKSPACE_UPSERT, DEFAULT_BEFORE_INFER_TIMEOUT_MS, DEFAULT_CLIENT_READ_MAX_BYTES,
    DEFAULT_EXITED_TTL_SECS, DEFAULT_FS_LIST_LIMIT, DEFAULT_INLINE_OUTPUT_BYTES,
    DEFAULT_KILL_GRACE_MS, DEFAULT_MAX_EXITED_RETAINED, DEFAULT_MAX_SPOOL_FILE_BYTES,
    DEFAULT_PIPE_DRAIN_GRACE_MS, DEFAULT_PROC_DETAIL_TAIL_BYTES, DEFAULT_PROC_LOGS_TAIL_BYTES,
    DEFAULT_PROGRESS_HEARTBEAT_MS, DEFAULT_RAM_RING_BYTES, DEFAULT_WORKSPACE_CONTROL_NAMESPACE,
    DEFAULT_WORKSPACE_GROUP, DEFAULT_WORKSPACE_ID, DEFAULT_YIELD_MS, HOOK_WORKSPACE_CONTEXT,
    LABEL_WORKSPACE_ID, LABEL_WORKSPACE_NODE, MAX_BEFORE_INFER_BOT_BYTES,
    MAX_BEFORE_INFER_FG_BYTES, MAX_CLIENT_READ_BYTES, MAX_FS_LIST_DEPTH, MAX_FS_LIST_LIMIT,
    MAX_PROC_LOGS_WAIT_MS, MAX_WORKSPACE_EXTRA_DIRS, MAX_WORKSPACE_ID_LEN, MAX_WORKSPACE_NAME_LEN,
    MAX_WORKSPACES_PER_NODE, MirrorMode, MirrorProfile, PersistedWorkspacesState, ProcessCounts,
    ProcessState, ProcessSummary, Result, SIGNAL_SUFFIX_PROC_EXITED, SIGNAL_SUFFIX_PROC_STARTED,
    SIGNAL_SUFFIX_SKILLS_SYNCED, SIGNAL_SUFFIX_WORKSPACES_CHANGED, STATE_KEY_WORKSPACES,
    SandboxLevel, SandboxMode, SandboxReport, TOOL_DELETE_SKILL, TOOL_EXEC, TOOL_INSTALL_SKILL,
    TOOL_PROC, TOOL_PULL_BLOB, TOOL_PUSH_BLOB, WORKSPACES_STATE_SCHEMA_VERSION, WorkspaceConfig,
    WorkspaceConfigTestReport, WorkspaceError, WorkspaceFsEntry, WorkspaceFsEntryKind,
    WorkspaceFsExportBlobRequest, WorkspaceFsExportBlobResponse, WorkspaceFsListRequest,
    WorkspaceFsListResponse, WorkspaceFsReadRequest, WorkspaceFsReadResponse, WorkspaceHealth,
    WorkspaceHealthCheck, WorkspaceKillReport, WorkspaceKillRequest, WorkspaceLimits,
    WorkspaceListRequest, WorkspaceListResponse, WorkspaceProbeSummary, WorkspaceProcDetail,
    WorkspaceProcGetRequest, WorkspaceProcInputRequest, WorkspaceProcInputResponse,
    WorkspaceProcLogsRequest, WorkspaceProcLogsResponse, WorkspaceProcsReport,
    WorkspaceProcsRequest, WorkspaceRecord, WorkspaceRemoveRequest, WorkspaceRemoveResponse,
    WorkspaceStatus, WorkspaceStatusReport, WorkspaceUpsertRequest, WorkspaceUpsertResponse,
    is_valid_workspace_id,
};
#[cfg(feature = "host")]
pub use handler::WorkspaceManager;
#[cfg(feature = "host")]
pub use network::{
    CHINA_MIRROR_ENV_DEFAULTS, apply_mirror_defaults, resolve_mirror_profile, select_mirror_profile,
};
#[cfg(feature = "host")]
pub use path::{CollectedWorkspaceFile, WorkspaceDir, WorkspaceDirs, WorkspaceFileSlice};
#[cfg(feature = "host")]
pub use platform::{
    LinuxSandboxPlan, MacosRwEntry, MacosSandboxPlan, MacosSeatbeltInvocation,
    build_linux_sandbox_plan, build_macos_sandbox_plan, compile_macos_seatbelt_profile,
};
#[cfg(feature = "host")]
pub use probe::{WorkspaceProbe, probe_workspace};
#[cfg(feature = "host")]
pub use proc_manager::{
    ExecRequest, ExecResponse, ProcRequest, ProcResponse, ProcessManager, ProcessManagerConfig,
};
#[cfg(feature = "host")]
pub use skill_sync::{SkillSyncSnapshot, SkillSyncer};
#[cfg(feature = "host")]
pub use skill_tools::{
    DeleteSkillRequest, DeleteSkillResponse, InstallSkillRequest, InstallSkillResponse,
    delete_skill, install_skill,
};
#[cfg(feature = "host")]
pub use spool::{
    CrFolder, IncrementalOutputSlice, InlineOutputSnapshot, OutputSpool, ReadonlyLogSlice,
    SpoolConfig,
};
