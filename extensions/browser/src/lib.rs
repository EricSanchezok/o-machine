// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! First-party hot-pluggable browser automation extension for O-Machine (`om-ext-browser`).
//!
//! Architecture boundaries:
//! - Pure Rust `ExtensionPlane` sidecar (`oms-ext-browser`) wrapping pinned `PinchTab` behind an
//!   internal [`backend::BrowserBackend`] seam (`unsafe_code = "forbid"`, zero `kernel`/`gateway`
//!   production dependencies).
//! - Companion CLI (`om-browser`) speaking typed `browser.*` Control Plane RPCs via
//!   [`BrowserControlClient`].

#[cfg(feature = "host")]
pub mod backend;
#[cfg(feature = "host")]
pub mod blob_bridge;
#[cfg(feature = "client")]
pub mod cli;
pub mod client;
pub mod contract;
pub mod env;
#[cfg(feature = "host")]
pub mod handler;
#[cfg(feature = "host")]
pub mod layout;
#[cfg(feature = "host")]
pub mod security;
#[cfg(feature = "host")]
pub mod session;
#[cfg(feature = "host")]
pub mod vault;

pub use client::BrowserControlClient;
pub use contract::{
    ActRequest, ActResponse, ActStep, ActStepOutcome, BrowserConfig, BrowserError,
    BrowserHandoffControlRequest, BrowserLimits, BrowserProfileListReport, BrowserProfileRequest,
    BrowserProfileSummary, BrowserStateDeleteRequest, BrowserStateListReport, BrowserStateRequest,
    BrowserStateSummary, BrowserStatusReport, BrowserTabCloseReport, BrowserTabCloseRequest,
    BrowserTabInputRequest, BrowserTabListReport, BrowserTabListRequest, CONTROL_CREDENTIAL_DELETE,
    CONTROL_CREDENTIAL_LIST, CONTROL_CREDENTIAL_SET, CONTROL_HANDOFF_PAUSE, CONTROL_HANDOFF_RESUME,
    CONTROL_PROFILE_CREATE, CONTROL_PROFILE_DELETE, CONTROL_PROFILE_LIST, CONTROL_STATE_DELETE,
    CONTROL_STATE_LIST, CONTROL_STATE_LOAD, CONTROL_STATE_SAVE, CONTROL_STATUS, CONTROL_TAB_CLOSE,
    CONTROL_TAB_INPUT, CONTROL_TAB_LIST, CredentialDeleteRequest, CredentialListReport,
    CredentialSetRequest, CredentialSummary, DEFAULT_BROWSER_CONTROL_NAMESPACE,
    DEFAULT_BROWSER_GROUP, DownloadRequest, DownloadResponse, HOOK_BEFORE_INFER_TABS,
    HandoffAction, HandoffRequest, HandoffResponse, IdpiNotice, InspectKind, InspectRequest,
    InspectResponse, MouseButton, OpenRequest, OpenResponse, Result, SecretField, SnapAfter,
    SnapshotMode, SnapshotRequest, SnapshotResponse, StealthLevel, TOOL_ACT, TOOL_DOWNLOAD,
    TOOL_HANDOFF, TOOL_INSPECT, TOOL_OPEN, TOOL_SNAPSHOT, TabStatus, TabSummary,
};
#[cfg(feature = "host")]
pub use handler::BrowserManager;
#[cfg(feature = "host")]
pub use layout::BrowserLayout;
#[cfg(feature = "host")]
pub use security::SecurityPolicy;
#[cfg(feature = "host")]
pub use session::{IdleSweepReport, SessionManager};
#[cfg(feature = "host")]
pub use vault::{BrowserCredentialVault, BrowserMasterKey, generate_totp_sha1_base32};
