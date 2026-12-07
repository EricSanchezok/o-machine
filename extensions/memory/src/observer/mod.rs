// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Warm Path ingestion subsystem: O-Machine Tape Formatter, anti-echo filtering, structured
//! `utility_model` extraction, hard Bot ACL write clamping, and `SignalBus` observer worker.

pub mod extract;
pub mod tape;

pub use extract::{
    ExtractedMemoryCandidate, ExtractionOutput, ExtractionTarget, GatewayTextGenerator,
    TextGenerator, build_extraction_request, clamp_extracted_bank, parse_extraction_response,
    prompt_allowed_write_banks,
};
pub use tape::{
    DEFAULT_MAX_CHUNK_CHARS, FormattedTapeChunk, PRIOR_CONTEXT_EVENTS, RenderedEventLine,
    TapeRenderMode, chunk_events_for_extraction, format_event_line, is_memory_capability_name,
    strip_recalled_memory_blocks,
};
