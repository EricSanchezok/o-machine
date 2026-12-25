// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! First-party hot-pluggable cognitive long-term memory extension for O-Machine (`om-ext-memory`),
//! built exclusively on [`sdk`], [`host`], and [`proto`] with zero direct production dependency on
//! `kernel` or `gateway`.
//!
//! Delivered as two decoupled out-of-process binaries:
//! - `oms-ext-memory` (`host` feature): supervised extension daemon serving bi-temporal SQLite
//!   storage, semantic-free ACL banks, hybrid multi-channel `BeforeInfer` recall hooks, `memory__*`
//!   capabilities, and `memory.*` Control Plane RPCs.
//! - `om-memory` (`client` feature): companion CLI automatically dispatched by `om memory ...`.

pub mod bank;
pub mod config;
pub mod contract;
pub mod env;

#[cfg(feature = "client")]
pub mod cli;
#[cfg(feature = "client")]
pub mod client;

#[cfg(feature = "host")]
pub mod acl;
#[cfg(feature = "host")]
pub mod backend;
#[cfg(feature = "host")]
pub mod dream;
#[cfg(feature = "host")]
pub mod embed;
#[cfg(feature = "host")]
pub mod export;
#[cfg(feature = "host")]
mod handler;
#[cfg(feature = "host")]
pub mod model;
#[cfg(feature = "host")]
pub mod observer;
#[cfg(feature = "host")]
pub mod recall;
#[cfg(feature = "host")]
pub(crate) mod util;

#[cfg(feature = "host")]
pub use acl::{
    BankAclResolver, BotMeta, BotMetaProvider, EffectiveBankAccess, GatewayBotMetaProvider,
};
#[cfg(feature = "host")]
pub use backend::{
    BackendHealth, BackendStats, Bm25Hit, CandidateQueryOpts, CommitMentalModelOutcome,
    EmbeddingBackfillItem, EmbeddingBackfillReport, ForgetMemoryInput, ForgetMemoryOutcome,
    GraphHit, MAX_ITEMS_PER_CLUSTER, MemoryBackend, MentalModelSlotAction, ObservationCluster,
    SetMentalModelOutcome, SqliteBackend, StreamCursor, UnembeddedMemory, UpsertMentalModelOutcome,
    VersionedMentalModel, WriteMemoryInput, WriteMemoryOutcome,
};
pub use bank::{
    bank_pattern_matches, bot_private_bank, is_bot_bank, is_self_bank, is_shared_bank,
    validate_bank_path, validate_bank_pattern,
};
#[cfg(feature = "client")]
pub use client::MemoryControlClient;
pub use config::{
    DEFAULT_CLUSTER_MIN_ITEMS, DEFAULT_DREAM_IDLE_MINS, DEFAULT_MAX_INJECT_BYTES,
    DEFAULT_RECENCY_ALPHA, DEFAULT_WARM_DEBOUNCE_SECS, MAX_CLUSTER_MIN_ITEMS, MAX_DREAM_IDLE_MINS,
    MAX_MAX_INJECT_BYTES, MAX_RECENCY_ALPHA, MAX_WARM_DEBOUNCE_SECS, MIN_CLUSTER_MIN_ITEMS,
    MIN_DREAM_IDLE_MINS, MIN_MAX_INJECT_BYTES, MIN_RECENCY_ALPHA, MIN_WARM_DEBOUNCE_SECS,
    MemoryRuntimeConfig,
};
pub use contract::{
    BANK_BOT_PREFIX, BANK_SELF_PREFS, BANK_SELF_PRIVATE, BANK_WORK_PREFIX, BankAclGrantInput,
    BankAclRule, BankPermission, BankSummary, CONFIG_KEY_CLUSTER_MIN_ITEMS,
    CONFIG_KEY_DREAM_IDLE_MINS, CONFIG_KEY_EMBEDDER, CONFIG_KEY_HF_ENDPOINT,
    CONFIG_KEY_MAX_INJECT_BYTES, CONFIG_KEY_MODE, CONFIG_KEY_MODEL, CONFIG_KEY_MODEL_SLOT,
    CONFIG_KEY_REASONING_EFFORT, CONFIG_KEY_RECENCY_ALPHA, CONFIG_KEY_RERANKER,
    CONFIG_KEY_WARM_DEBOUNCE_SECS, CONTROL_ACL_GET, CONTROL_ACL_SET, CONTROL_BANK_LIST,
    CONTROL_DREAM, CONTROL_ENTITY_LIST, CONTROL_EPISODE_LIST, CONTROL_EXPORT, CONTROL_FORGET,
    CONTROL_GRAPH, CONTROL_INSPECT, CONTROL_LIST, CONTROL_MODEL_DELETE, CONTROL_MODEL_SET,
    CONTROL_MODELS, CONTROL_REMEMBER, CONTROL_SEARCH, CONTROL_STATUS, CONTROL_TEST_CONFIG,
    DEFAULT_MENTAL_MODEL_SLOT_BYTES, EdgeKind, EmbedderMode, EntitySummary, EpisodeRecord,
    HOOK_RECALL_BOT, HOOK_RECALL_SELF, HOOK_RECALL_SHARED, MAX_BANK_PATH_LEN,
    MAX_MEMORY_CONTENT_BYTES, MAX_MENTAL_MODEL_PROMPT_BYTES, MAX_MENTAL_MODEL_SLUG_LEN,
    MAX_PEER_PROFILES_SLOT_BYTES, MAX_SELF_PREFS_SLOT_BYTES, MAX_SELF_PRIVATE_SLOT_BYTES,
    MEMORY_CAPABILITY_GROUP, MEMORY_CONTROL_NAMESPACE, MEMORY_EXTENSION_ID,
    MEMORY_INTERFACE_CONTRACT, MIN_MENTAL_MODEL_SLOT_BYTES, MemoryAclGetRequest,
    MemoryAclGetResponse, MemoryAclSetRequest, MemoryAclSetResponse, MemoryBankListResponse,
    MemoryConfigTestReport, MemoryDetail, MemoryDreamReport, MemoryDreamRequest, MemoryEdgeRecord,
    MemoryEntityLink, MemoryEntityListRequest, MemoryEntityListResponse, MemoryEpisodeListRequest,
    MemoryEpisodeListResponse, MemoryError, MemoryExportRequest, MemoryExportResponse,
    MemoryForgetRequest, MemoryForgetResponse, MemoryGraphRequest, MemoryGraphResponse, MemoryHit,
    MemoryInspectRequest, MemoryInspectResponse, MemoryKind, MemoryListRequest, MemoryListResponse,
    MemoryMode, MemoryModelDeleteRequest, MemoryModelDeleteResponse, MemoryModelSetRequest,
    MemoryModelSetResponse, MemoryModelsResponse, MemoryOrigin, MemoryRecord,
    MemoryRememberRequest, MemoryRememberResponse, MemorySearchRequest, MemorySearchResponse,
    MemoryStatusReport, MentalModelRecord, ProviderStatus, RecallExplain, RerankerMode, Result,
    SIGNAL_DREAM_COMPLETED, SIGNAL_FORGOTTEN, SIGNAL_INGESTED, SIGNAL_UPDATED, SLOT_PEER_PROFILES,
    SLOT_SELF_PREFS, SLOT_SELF_PRIVATE, TOOL_DRILL_DOWN, TOOL_FORGET, TOOL_RECALL, TOOL_REMEMBER,
    validate_mental_model_slug,
};
#[cfg(feature = "host")]
pub use dream::{
    ConflictRelation, ConflictStageStats, ConflictVerdict, ConsolidateStageStats, Dreamer,
    DreamerInit, EntityMergeVerdict, GatewaySlotPublisher, MAX_OBSERVATION_PROMPT_BYTES,
    MentalModelCompileOptions, MentalModelStageStats, ObservationSynthesis, SlotPublisher,
    build_conflict_request, build_entity_merge_request, build_mental_model_request,
    build_observation_request, clamp_markdown_bytes, parse_conflict_response,
    parse_entity_merge_response, parse_observation_response, run_conflict_resolution,
    run_entity_and_observation_consolidation, run_mental_model_compilation,
};
#[cfg(feature = "host")]
pub use embed::{
    DEFAULT_E5_MIN_ADMIT_SIM, DEFAULT_E5_NEAR_DUP_SIM, DEFAULT_E5_SEMANTIC_EDGE_SIM,
    DEFAULT_RERANKER_MIN_SCORE, Embedder, EmbeddingCalibration, Reranker, decode_f32_le,
    dot_product, encode_f32_le, l2_normalize,
};
#[cfg(feature = "host")]
pub use export::{export_memory_markdown, render_export_markdown};
#[cfg(feature = "host")]
pub use handler::{MemoryManager, MemoryManagerInit};
#[cfg(feature = "host")]
pub use model::{
    BackfillRunSummary, CachedModelPaths, DEFAULT_BACKFILL_BATCH_SIZE, DEFAULT_BACKFILL_YIELD,
    E5_SMALL_DIM, E5_SMALL_INT8_BUNDLE, E5_SMALL_MODEL_ID, HF_CHINA_MIRROR_ENDPOINT,
    HF_GLOBAL_ENDPOINT, LocalOnnxEmbedder, LocalOnnxReranker, MMARCO_MINILM_INT8_BUNDLE,
    MMARCO_MINILM_MODEL_ID, ModelArtifactSpec, ModelBundleSpec, ModelRuntimeCoordinator,
    build_artifact_url, ensure_model_bundle, extract_reranker_logits, mean_pool_and_normalize,
    normalize_hf_endpoint, resolve_hf_endpoint, run_embedding_backfill, select_hf_endpoint,
    sigmoid_score,
};
#[cfg(feature = "host")]
pub use observer::{
    DEFAULT_MAX_CHUNK_CHARS, ExtractedMemoryCandidate, ExtractionOutput, ExtractionTarget,
    FormattedTapeChunk, GatewayTextGenerator, PRIOR_CONTEXT_EVENTS, RenderedEventLine,
    TapeRenderMode, TextGenerator, WarmObserver, WarmObserverInit, build_extraction_request,
    chunk_events_for_extraction, clamp_extracted_bank, format_event_line,
    is_memory_capability_name, parse_extraction_response, prompt_allowed_write_banks,
    strip_recalled_memory_blocks,
};
#[cfg(feature = "host")]
pub use recall::{
    CoreferenceWindow, RecallEngine, RecallQuery, TemporalWindow, format_utc_date,
    is_short_or_anaphoric, is_trivial_ack, pack_recalled_memory_xml, parse_temporal_cue,
};
