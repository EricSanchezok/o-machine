// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unified agent runtime core: `PriorityInbox`, `run_turn` loop, context alignment,
//! `TurnSurface`, and shared static prompt renderers.

mod align;
mod config;
mod inbox;
mod media_prune;
mod prompt;
mod recovery;
mod surface;
mod turn;

pub use align::{
    align_context_items, select_bot_cut, select_foreground_cut, trim_context_for_overflow,
};
pub use inbox::{Envelope, PriorityInbox};
pub use media_prune::{
    advance_cold_media_watermark, prune_event_media, prune_historical_media_for_overflow,
};
pub use proto::identity::FieldPatch;
pub use proto::runtime::{
    ForegroundConcurrencyConfig, ForegroundConcurrencyPatch, RuntimeConfigPatch, RuntimeConfigView,
    StaticSlot,
};

pub(crate) use align::{
    archive_transcript_budget, archived_summary_event, compute_usage_pct, estimate_context_tokens,
    estimate_parts_tokens, exceeds_compaction_watermark, flatten_parts_text,
    format_archive_transcript,
};
pub(crate) use config::{LiveConfig, LiveConfigSnapshot};
pub(crate) use prompt::{
    append_static_slots, has_rendered_static_slots, render_blob_rule,
    render_capability_group_instructions, render_delegatable_capability_groups,
    render_model_routes_section, render_skills_section,
};
pub(crate) use surface::TurnSurface;
pub(crate) use turn::{
    BarrierDecision, TurnDeps, TurnHost, TurnOutcome, format_channel_source_header,
    format_recorded_source_header, format_source_header, prepend_attribution, run_turn,
    validate_non_empty_parts,
};
