// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Reserved macOS sandbox seam.
//!
//! Process spawning, process-group cleanup (`ProcessGroup::leader()` + `KillOnDrop`), and signal
//! handling are shared with Linux via `platform::unix`. OS-native Seatbelt (`sandbox-exec` SBPL)
//! confinement is intentionally deferred behind this seam rather than hand-rolling brittle policy
//! templates; effective isolation is surfaced honestly via [`SandboxReport`].

use crate::contract::{Result, SandboxLevel, SandboxMode, SandboxReport, WorkspaceError};

/// Reports active macOS execution posture (POSIX `ProcessGroup` + `cap-std` blob confinement).
pub fn probe_sandbox(mode: SandboxMode) -> Result<SandboxReport> {
    if mode == SandboxMode::Strict {
        return Err(WorkspaceError::SandboxUnavailable(
            "strict OS filesystem sandbox is not yet enabled on macOS (Seatbelt seam reserved)"
                .to_owned(),
        ));
    }

    Ok(SandboxReport {
        os: "macos".to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        requested_mode: mode,
        effective_level: SandboxLevel::ProcessGroupOnly,
        landlock_active: false,
        oom_score_adj_active: false,
        note: "macOS Seatbelt seam reserved; running with POSIX ProcessGroup + cap-std path confinement".to_owned(),
    })
}
