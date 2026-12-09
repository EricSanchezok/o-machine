// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! First-party hot-pluggable workspace execution and binary blob-bridging extension for
//! O-Machine (`om-ext-workspace`), built exclusively on [`sdk`] and [`host`] with zero direct
//! dependency on `kernel` or `gateway`.
//!
//! Delivered as two decoupled out-of-process binaries:
//! - `oms-ext-workspace` (`host` feature): Cloud Linux Sidecar / supervised extension daemon
//!   serving `exec`, `proc`, `pull_blob`, `push_blob`, `BotStatus::Closed` process reaping, and
//!   `workspace.*` Control Plane RPCs.
//! - `om-workspace` (`client` feature): companion CLI automatically dispatched by `om workspace ...`.

pub mod contract;
pub mod env;

#[cfg(feature = "client")]
pub mod cli;
#[cfg(feature = "client")]
pub mod client;

#[cfg(feature = "host")]
pub mod blob_bridge;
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
#[cfg(feature = "client")]
pub use client::WorkspaceControlClient;
pub use contract::{
    CONTROL_KILL, CONTROL_PROCS, CONTROL_STATUS, DEFAULT_EXITED_TTL_SECS,
    DEFAULT_INLINE_OUTPUT_BYTES, DEFAULT_KILL_GRACE_MS, DEFAULT_MAX_EXITED_RETAINED,
    DEFAULT_MAX_SPOOL_FILE_BYTES, DEFAULT_PIPE_DRAIN_GRACE_MS, DEFAULT_PROGRESS_HEARTBEAT_MS,
    DEFAULT_RAM_RING_BYTES, DEFAULT_WORKSPACE_CONTROL_NAMESPACE, DEFAULT_WORKSPACE_GROUP,
    DEFAULT_YIELD_MS, MirrorMode, MirrorProfile, ProcessCounts, ProcessState, ProcessSummary,
    Result, SandboxLevel, SandboxMode, SandboxReport, TOOL_DELETE_SKILL, TOOL_EXEC,
    TOOL_INSTALL_SKILL, TOOL_PROC, TOOL_PULL_BLOB, TOOL_PUSH_BLOB, WorkspaceConfig, WorkspaceError,
    WorkspaceKillReport, WorkspaceKillRequest, WorkspaceLimits, WorkspaceMount,
    WorkspaceMountStatus, WorkspaceProcsReport, WorkspaceProcsRequest, WorkspaceStatusReport,
};
#[cfg(feature = "host")]
pub use handler::WorkspaceManager;
#[cfg(feature = "host")]
pub use network::{
    CHINA_MIRROR_ENV_DEFAULTS, apply_mirror_defaults, resolve_mirror_profile, select_mirror_profile,
};
#[cfg(feature = "host")]
pub use path::{CollectedWorkspaceFile, WorkspaceDir};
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
pub use spool::{CrFolder, IncrementalOutputSlice, InlineOutputSnapshot, OutputSpool, SpoolConfig};
