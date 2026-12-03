// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unified agent runtime core: `PriorityInbox`, `run_turn` loop, context alignment, and `ContextHook`.

mod align;
mod config;
mod hook;
mod inbox;
mod turn;

pub use align::{
    align_context_items, select_bot_cut, select_foreground_cut, trim_context_for_overflow,
};
pub use config::{ModelOverridePatch, RuntimeConfigPatch, RuntimeConfigView};
pub use hook::{ContextHook, DynamicInjector, HookTarget, HookView, StaticSlot};
pub use inbox::{Envelope, PriorityInbox};

pub(crate) use align::{
    archive_transcript_budget, archived_summary_event, exceeds_compaction_watermark,
    format_archive_transcript,
};
pub(crate) use config::{LiveConfig, LiveConfigSnapshot};
pub(crate) use hook::{DynamicHookInput, append_static_slots, collect_dynamic_hook_parts};
pub(crate) use turn::{
    TurnDeps, TurnHost, TurnOutcome, format_source_header, prepend_attribution, run_turn,
    validate_non_empty_parts,
};
