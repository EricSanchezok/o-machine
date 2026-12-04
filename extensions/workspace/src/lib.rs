// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! First-party hot-pluggable workspace execution and binary blob-bridging extension for
//! O-Machine (`om-ext-workspace`), built exclusively on [`sdk`] and [`host`] with zero direct
//! dependency on `kernel` or `gateway`.

#[cfg(feature = "host")]
pub mod blob_bridge;
#[cfg(feature = "client")]
pub mod cli;
#[cfg(feature = "client")]
pub mod client;
pub mod contract;
pub mod env;
#[cfg(feature = "host")]
pub mod handler;
#[cfg(feature = "host")]
pub mod path;
#[cfg(feature = "host")]
pub mod platform;
#[cfg(feature = "host")]
pub mod proc_manager;
#[cfg(feature = "host")]
pub mod spool;

#[cfg(feature = "host")]
pub use blob_bridge::{
    PullBlobRequest, PullBlobResponse, PushBlobRequest, PushBlobResponse, detect_mime, pull_blob,
    push_blob,
};
#[cfg(feature = "client")]
pub use client::WorkspaceControlClient;
pub use contract::{
    CTRL_KILL, CTRL_PROCS, CTRL_STATUS, DEFAULT_EXITED_TTL_SECS, DEFAULT_INLINE_OUTPUT_BYTES,
    DEFAULT_KILL_GRACE_MS, DEFAULT_MAX_EXITED_RETAINED, DEFAULT_MAX_SPOOL_FILE_BYTES,
    DEFAULT_PIPE_DRAIN_GRACE_MS, DEFAULT_PROGRESS_HEARTBEAT_MS, DEFAULT_RAM_RING_BYTES,
    DEFAULT_WORKSPACE_GROUP, DEFAULT_YIELD_MS, ProcessState, ProcessSummary, Result, SandboxLevel,
    SandboxMode, SandboxReport, TOOL_EXEC, TOOL_PROC, TOOL_PULL_BLOB, TOOL_PUSH_BLOB,
    WORKSPACE_CONTROL_NAMESPACE, WorkspaceConfig, WorkspaceError, WorkspaceKillReport,
    WorkspaceLimits, WorkspaceMount, WorkspaceMountStatus, WorkspaceProcsReport,
    WorkspaceStatusReport,
};
#[cfg(feature = "host")]
pub use handler::WorkspaceManager;
#[cfg(feature = "host")]
pub use path::{WorkspaceDir, sanitize_relative_path};
#[cfg(feature = "host")]
pub use platform::{
    ExitDiagnostics, LINUX_LANDLOCK_RO_DEFAULTS, LINUX_LANDLOCK_RW_DEFAULTS, LaunchSpec,
    LinuxSandboxPlan, NON_INTERACTIVE_ENV_DEFAULTS, SpawnedChild, build_linux_sandbox_plan,
    parse_cgroup_oom_kill_count, probe_sandbox,
};
#[cfg(feature = "host")]
pub use proc_manager::{
    ExecRequest, ExecResponse, ProcInspectResponse, ProcRequest, ProcessManager,
};
#[cfg(feature = "host")]
pub use spool::{
    DiskSpoolWriter, IncrementalOutputSlice, InlineOutputSnapshot, OutputSpool, SpoolConfig,
};
