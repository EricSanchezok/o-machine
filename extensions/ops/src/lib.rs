// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! First-party host-managed self-administration extension (`om-ext-ops` / `oms-ext-ops`).
//!
//! Exposes a single Bot-only capability group (`ext_ops_control`, contract `ops@1.0`) with one
//! guarded tool (`ext_ops_control__om`) backed by the `om` CLI and single-source operational
//! skills (`omachine-ops`, `omachine-shared`) embedded directly from repository `skills/`.

pub mod contract;
pub mod env;
pub mod guard;
pub mod handler;
pub mod runner;
pub mod skills;

pub use contract::{
    DEFAULT_TIMEOUT_SECS, MAX_ARGS, MAX_OUTPUT_BYTES, MAX_STDIN_BYTES, MAX_TIMEOUT_SECS,
    OPS_CONTROL_GROUP, OPS_EXTENSION_ID, OPS_INTERFACE_NAME, OPS_TOOL_OM, OmExecRequest, OpsError,
    Result,
};
pub use guard::validate_om_args;
pub use handler::OpsHandler;
pub use runner::{
    OmExecOutput, OmRunner, OmRunnerConfig, collect_companion_search_paths,
    project_capability_output, redact_secret, truncate_head_tail,
};
pub use skills::{
    EMBEDDED_OPS_SKILLS, EmbeddedOpsSkill, EmbeddedSkillFile, build_remote_skills,
    ops_skill_requirements, parse_frontmatter_description,
};
