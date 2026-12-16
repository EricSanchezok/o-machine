// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Offline unit tests for the Phase 3 Cold Path `Dreamer` pipeline (reasoning-first conflict
//! supersession, hypothetical filtering, explicit protection, reversible entity consolidation,
//! observation clustering, diff-gated `StaticSlot` compilation) and Markdown export.

use std::collections::VecDeque;
use std::error::Error;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use om_ext_memory::{
    ConflictRelation, Dreamer, DreamerInit, EdgeKind, EmbeddingCalibration, EpisodeRecord,
    MAX_SELF_PREFS_SLOT_BYTES, MAX_SELF_PRIVATE_SLOT_BYTES, MemoryBackend as _, MemoryDreamRequest,
    MemoryError, MemoryExportRequest, MemoryKind, MemoryMode, MemoryOrigin, MemoryRuntimeConfig,
    Result as MemoryResult, SLOT_SELF_PREFS, SLOT_SELF_PRIVATE, SlotPublisher, SqliteBackend,
    TextGenerator, WriteMemoryInput, clamp_markdown_bytes, export_memory_markdown,
    parse_conflict_response, parse_entity_merge_response, parse_observation_response,
    run_conflict_resolution, run_entity_and_observation_consolidation,
    run_mental_model_compilation, slot_budget_for_slug,
};
use proto::AgentExposure;
use proto::oracle::InferenceGenerateRequest;
use proto::runtime::{MAX_SLOT_BYTES_PER_EXTENSION, StaticSlot};
use sdk::CancelToken;
use tempfile::tempdir;

use crate::DisabledEmbedder;

type TestResult = Result<(), Box<dyn Error>>;

struct QueueGenerator {
    responses: Mutex<VecDeque<MemoryResult<String>>>,
    seen_prompts: Mutex<Vec<String>>,
}

impl QueueGenerator {
    fn new(items: Vec<MemoryResult<String>>) -> Self {
        Self {
            responses: Mutex::new(items.into()),
            seen_prompts: Mutex::new(Vec::new()),
        }
    }

    fn push(&self, item: MemoryResult<String>) {
        self.responses
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back(item);
    }

    fn calls(&self) -> usize {
        self.seen_prompts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }
}

#[async_trait]
impl TextGenerator for QueueGenerator {
    async fn generate(&self, req: InferenceGenerateRequest) -> MemoryResult<String> {
        let user_text = req
            .parts
            .first()
            .and_then(|p| p.as_text())
            .unwrap_or_default()
            .to_owned();
        self.seen_prompts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(user_text);
        self.responses
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop_front()
            .unwrap_or_else(|| {
                Err(MemoryError::Transport(
                    "empty test generator queue".to_owned(),
                ))
            })
    }
}

#[derive(Default)]
struct RecordingSlotPublisher {
    puts: Mutex<Vec<StaticSlot>>,
    deletes: Mutex<Vec<String>>,
}

impl RecordingSlotPublisher {
    fn puts(&self) -> Vec<StaticSlot> {
        self.puts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn deletes(&self) -> Vec<String> {
        self.deletes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

#[async_trait]
impl SlotPublisher for RecordingSlotPublisher {
    async fn put_slot(&self, slot: &StaticSlot) -> MemoryResult<()> {
        self.puts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(slot.clone());
        Ok(())
    }

    async fn delete_slot(&self, slot_id: &str) -> MemoryResult<bool> {
        self.deletes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(slot_id.to_owned());
        Ok(true)
    }
}

struct SemanticConflictGenerator;

#[async_trait]
impl TextGenerator for SemanticConflictGenerator {
    async fn generate(&self, req: InferenceGenerateRequest) -> MemoryResult<String> {
        let user = req
            .parts
            .first()
            .and_then(|p| p.as_text())
            .unwrap_or_default();
        if user.contains("NEWER_MEMORY") && user.contains("Joked:") {
            Ok(r#"{"reasoning":"It is a joke","is_hypothetical_or_question":true,"relation":"supersede"}"#.to_owned())
        } else if user.contains("espresso every morning") && user.contains("pour-over Ethiopian") {
            Ok(r#"{"reasoning":"Replaced espresso with pour-over","is_hypothetical_or_question":false,"relation":"supersede"}"#.to_owned())
        } else {
            Ok(r#"{"reasoning":"Unrelated","is_hypothetical_or_question":false,"relation":"unrelated"}"#.to_owned())
        }
    }
}

fn write_input(
    bank: &str,
    content: &str,
    origin: MemoryOrigin,
    ts_ms: i64,
    entities: &[&str],
    tags: &[&str],
) -> WriteMemoryInput {
    WriteMemoryInput {
        bank: bank.to_owned(),
        kind: MemoryKind::Experience,
        content: content.to_owned(),
        tags: tags.iter().map(|s| (*s).to_owned()).collect(),
        entities: entities.iter().map(|s| (*s).to_owned()).collect(),
        origin,
        source_actor: "foreground".to_owned(),
        confidence: 0.9,
        valid_from_ms: Some(ts_ms),
        ingested_at_ms: ts_ms,
        episode_id: None,
        stream_key: Some("foreground".to_owned()),
        start_event_id: Some(1),
        end_event_id: Some(2),
        embedding: None,
        calibration: EmbeddingCalibration::default(),
    }
}

#[tokio::test]
async fn conflict_resolution_filters_hypotheticals_protects_explicit_and_supersedes_true_updates()
-> TestResult {
    let dir = tempdir()?;
    let backend = SqliteBackend::open(dir.path().join("conflict.db")).await?;
    let t0 = 1_796_600_000_000_i64;

    // 1. Parser accepts markdown-fenced reasoning-first JSON.
    let parsed = parse_conflict_response(
        "```json\n{\"reasoning\":\"User moved from espresso to pour-over\",\"is_hypothetical_or_question\":false,\"relation\":\"supersede\"}\n```",
    )?;
    assert_eq!(parsed.relation, ConflictRelation::Supersede);
    assert!(!parsed.is_hypothetical_or_question);

    // 2. Explicit fact must be protected against extracted contradiction.
    let m_explicit = backend
        .remember(write_input(
            "self/private",
            "Emergency contact is Mom.",
            MemoryOrigin::Explicit,
            t0,
            &["Emergency Contact"],
            &["family"],
        ))
        .await?
        .memory;
    let _m_extracted_challenge = backend
        .remember(write_input(
            "self/private",
            "Casual mention: maybe list a friend as emergency contact.",
            MemoryOrigin::Extracted,
            t0 + 1_000,
            &["Emergency Contact"],
            &["family"],
        ))
        .await?
        .memory;

    // 3. Extracted preference + hypothetical joke + real update.
    let m_old_coffee = backend
        .remember(write_input(
            "self/prefs",
            "User drinks double-shot espresso every morning.",
            MemoryOrigin::Extracted,
            t0 + 2_000,
            &["Coffee"],
            &["preference"],
        ))
        .await?
        .memory;
    let _m_joke = backend
        .remember(write_input(
            "self/prefs",
            "Joked: what if I moved to Antarctica and drank only green tea coffee?",
            MemoryOrigin::Extracted,
            t0 + 3_000,
            &["Coffee"],
            &["preference"],
        ))
        .await?
        .memory;
    let m_real_update = backend
        .remember(write_input(
            "self/prefs",
            "Switched permanently from espresso to pour-over Ethiopian coffee.",
            MemoryOrigin::Extracted,
            t0 + 4_000,
            &["Coffee"],
            &["preference"],
        ))
        .await?
        .memory;

    let cancel = CancelToken::new();
    let target = proto::InferenceTarget::Slot(proto::ModelSlot::Utility);
    let stats = run_conflict_resolution(
        &backend,
        &SemanticConflictGenerator,
        &target,
        t0 + 10_000,
        &cancel,
    )
    .await?;
    assert_eq!(stats.superseded, 1);

    // Explicit fact untouched.
    let explicit_detail = backend
        .get_memory(&m_explicit.id)
        .await?
        .ok_or("missing explicit")?;
    assert!(explicit_detail.memory.is_active());

    // Old coffee superseded with `valid_to_ms` + `superseded_by` + `Supersedes` edge.
    let old_detail = backend
        .get_memory(&m_old_coffee.id)
        .await?
        .ok_or("missing old coffee")?;
    assert!(!old_detail.memory.is_active());
    assert_eq!(old_detail.memory.valid_to_ms, Some(t0 + 4_000));
    assert_eq!(
        old_detail.memory.superseded_by.as_deref(),
        Some(m_real_update.id.as_str())
    );
    assert!(
        old_detail
            .edges
            .iter()
            .any(|e| e.edge_kind == EdgeKind::Supersedes)
    );

    backend.close().await?;
    Ok(())
}

#[tokio::test]
async fn consolidation_merges_same_kind_aliases_synthesizes_observations_and_is_idempotent()
-> TestResult {
    let dir = tempdir()?;
    let backend = SqliteBackend::open(dir.path().join("consolidate.db")).await?;
    let embedder = DisabledEmbedder;
    let t0 = 1_796_600_000_000_i64;

    let ep = backend
        .upsert_episode(&EpisodeRecord {
            id: "ep_cons_1".to_owned(),
            stream_key: "foreground".to_owned(),
            bot_id: None,
            channel_id: None,
            start_event_id: 10,
            end_event_id: 14,
            started_at_ms: t0,
            ended_at_ms: t0 + 1_000,
            summary: "Rust coding habits".to_owned(),
            tags: vec!["rust".to_owned()],
            status: "active".to_owned(),
        })
        .await?;

    for i in 0..3_i64 {
        let mut w = write_input(
            "work/o-machine",
            &format!(
                "O-Machine engineering note #{i}: enforces zero unsafe code and clippy -D warnings."
            ),
            MemoryOrigin::Extracted,
            t0 + i * 1_000,
            if i == 0 {
                &["O-Machine"]
            } else {
                &["O-Machine core"]
            },
            &["rust"],
        );
        w.episode_id = Some(ep.id.clone());
        backend.remember(w).await?;
    }

    let generator = QueueGenerator::new(vec![
        // Stage 2a: confirm "O-Machine" == "O-Machine core"
        Ok(r#"{"reasoning":"Both refer to O-Machine repo","same_entity":true,"canonical_id":""}"#
            .to_owned()),
        // Stage 2b: synthesize observation for the 3-item cluster
        Ok(r#"{"observation":"O-Machine consistently enforces unsafe_code=forbid and clippy -D warnings across all crates.","tags":["rust","hygiene"],"entities":["O-Machine"],"confidence":0.95}"#.to_owned()),
    ]);

    let cancel = CancelToken::new();
    let target = proto::InferenceTarget::Slot(proto::ModelSlot::Utility);
    let stats = run_entity_and_observation_consolidation(
        &backend,
        &embedder,
        &generator,
        3,
        &target,
        t0 + 5_000,
        &cancel,
    )
    .await?;
    assert_eq!(stats.entities_consolidated, 1);
    assert_eq!(stats.observations_created, 1);
    assert!(backend.matches_any_entity("O-Machine core").await);

    // Re-running immediately produces zero duplicate observations or entity merges.
    let gen_empty = QueueGenerator::new(Vec::new());
    let second = run_entity_and_observation_consolidation(
        &backend,
        &embedder,
        &gen_empty,
        3,
        &target,
        t0 + 6_000,
        &cancel,
    )
    .await?;
    assert_eq!(second.entities_consolidated, 0);
    assert_eq!(second.observations_created, 0);
    assert_eq!(gen_empty.calls(), 0);

    backend.close().await?;
    Ok(())
}

#[tokio::test]
async fn mental_model_compiler_enforces_diff_gate_8kib_quota_deletion_and_export() -> TestResult {
    let dir = tempdir()?;
    let backend = Arc::new(SqliteBackend::open(dir.path().join("models.db")).await?);
    let t0 = 1_796_600_000_000_i64;

    assert_eq!(
        slot_budget_for_slug(SLOT_SELF_PRIVATE),
        MAX_SELF_PRIVATE_SLOT_BYTES
    );
    assert_eq!(
        slot_budget_for_slug(SLOT_SELF_PREFS),
        MAX_SELF_PREFS_SLOT_BYTES
    );
    const {
        assert!(
            MAX_SELF_PRIVATE_SLOT_BYTES + MAX_SELF_PREFS_SLOT_BYTES <= MAX_SLOT_BYTES_PER_EXTENSION
        );
    }
    assert!(clamp_markdown_bytes(&"a".repeat(10_000), 128).len() <= 128);

    let pref_mem = backend
        .remember(write_input(
            "self/prefs",
            "User prefers concise Chinese explanations and Rust.",
            MemoryOrigin::Explicit,
            t0,
            &["Rust"],
            &["style"],
        ))
        .await?
        .memory;
    backend
        .remember(write_input(
            "self/private",
            "User lives in Shanghai and works on O-Machine.",
            MemoryOrigin::Explicit,
            t0 + 1_000,
            &["O-Machine"],
            &["bio"],
        ))
        .await?;

    let slots = Arc::new(RecordingSlotPublisher::default());
    let generator = Arc::new(QueueGenerator::new(vec![
        Ok("## Preferences\n- Concise Chinese explanations\n- Rust".to_owned()),
        Ok("## Profile\n- Based in Shanghai, building O-Machine".to_owned()),
    ]));

    let cancel = CancelToken::new();
    let target = proto::InferenceTarget::Slot(proto::ModelSlot::Utility);
    let s1 = run_mental_model_compilation(
        backend.as_ref(),
        generator.as_ref(),
        slots.as_ref(),
        &target,
        false,
        t0 + 2_000,
        &cancel,
    )
    .await?;
    assert_eq!(
        (s1.models_recompiled, s1.slots_updated, s1.slots_deleted),
        (2, 2, 0)
    );
    let puts = slots.puts();
    assert_eq!(puts.len(), 2);
    assert_eq!(
        (puts[0].slot_id.as_str(), puts[0].exposure),
        (SLOT_SELF_PREFS, AgentExposure::Both)
    );
    assert_eq!(
        (puts[1].slot_id.as_str(), puts[1].exposure),
        (SLOT_SELF_PRIVATE, AgentExposure::Foreground)
    );

    // Pass 2 (`force_compile = true`) returning identical Markdown -> ZERO redundant `slot.put`!
    generator.push(Ok(
        "## Preferences\n- Concise Chinese explanations\n- Rust".to_owned()
    ));
    generator.push(Ok(
        "## Profile\n- Based in Shanghai, building O-Machine".to_owned()
    ));
    let s2 = run_mental_model_compilation(
        backend.as_ref(),
        generator.as_ref(),
        slots.as_ref(),
        &target,
        true,
        t0 + 3_000,
        &cancel,
    )
    .await?;
    assert_eq!((s2.models_recompiled, s2.slots_updated), (2, 0));
    assert_eq!(slots.puts().len(), 2);

    verify_export_and_slot_deletion(backend, generator, slots, pref_mem.id, t0).await
}

async fn verify_export_and_slot_deletion(
    backend: Arc<SqliteBackend>,
    generator: Arc<QueueGenerator>,
    slots: Arc<RecordingSlotPublisher>,
    pref_mem_id: String,
    t0: i64,
) -> TestResult {
    let exported = export_memory_markdown(
        backend.as_ref(),
        &MemoryExportRequest {
            bank: None,
            include_historical: false,
            include_models: true,
        },
    )
    .await?;
    assert_eq!((exported.active_count, exported.models_count), (2, 2));
    assert!(exported.markdown.contains("### `ext:memory:self_private`"));

    // Privacy regression: filtered export must NEVER leak unrelated mental models (e.g. self_private).
    let work_export = export_memory_markdown(
        backend.as_ref(),
        &MemoryExportRequest {
            bank: Some("work/atlas".to_owned()),
            include_historical: false,
            include_models: true,
        },
    )
    .await?;
    assert_eq!((work_export.active_count, work_export.models_count), (0, 0));
    assert!(!work_export.markdown.contains("self_private"));
    assert!(!work_export.markdown.contains("self_prefs"));

    let prefs_export = export_memory_markdown(
        backend.as_ref(),
        &MemoryExportRequest {
            bank: Some("self/prefs".to_owned()),
            include_historical: false,
            include_models: true,
        },
    )
    .await?;
    assert_eq!(
        (prefs_export.active_count, prefs_export.models_count),
        (1, 1)
    );
    assert!(prefs_export.markdown.contains("self_prefs"));
    assert!(!prefs_export.markdown.contains("self_private"));

    backend
        .forget(om_ext_memory::ForgetMemoryInput {
            memory_id: pref_mem_id,
            now_ms: t0 + 4_000,
            superseded_by: None,
        })
        .await?;
    let dreamer = Dreamer::spawn(DreamerInit {
        omachine: None,
        backend: Arc::clone(&backend) as Arc<dyn om_ext_memory::MemoryBackend>,
        embedder: Arc::new(DisabledEmbedder),
        generator: Arc::clone(&generator) as Arc<dyn TextGenerator>,
        slots: Arc::clone(&slots) as Arc<dyn SlotPublisher>,
        observer: None,
        coordinator: None,
        initial_config: MemoryRuntimeConfig::default(),
        tick_override: None,
    });
    assert_eq!(
        dreamer
            .dream_now(MemoryDreamRequest::default())
            .await?
            .slots_deleted,
        1
    );
    assert_eq!(slots.deletes(), vec![SLOT_SELF_PREFS.to_owned()]);
    dreamer.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn sleep_only_dreamer_does_not_retrigger_repeatedly_while_idle() -> TestResult {
    let dir = tempdir()?;
    let backend = Arc::new(SqliteBackend::open(dir.path().join("sleep_idle.db")).await?);
    let generator = Arc::new(QueueGenerator::new(Vec::new()));
    let slots = Arc::new(RecordingSlotPublisher::default());

    let dreamer = Dreamer::spawn(DreamerInit {
        omachine: None,
        backend: Arc::clone(&backend) as Arc<dyn om_ext_memory::MemoryBackend>,
        embedder: Arc::new(DisabledEmbedder),
        generator: Arc::clone(&generator) as Arc<dyn TextGenerator>,
        slots: Arc::clone(&slots) as Arc<dyn SlotPublisher>,
        observer: None,
        coordinator: None,
        initial_config: MemoryRuntimeConfig {
            mode: MemoryMode::SleepOnly,
            dream_idle_mins: 0,
            ..MemoryRuntimeConfig::default()
        },
        tick_override: Some(Duration::from_millis(25)),
    });

    // Run one initial cycle to clean seeded mental models and stamp `dream_last_run_ms`.
    dreamer.dream_now(MemoryDreamRequest::default()).await?;
    let ts_after_first = backend
        .get_meta("dream_last_run_ms")
        .await?
        .ok_or("missing dream_last_run_ms")?;

    // Multiple idle ticks MUST NOT re-trigger `SleepOnly` dreaming when no new activity occurred.
    tokio::time::sleep(Duration::from_millis(120)).await;
    let ts_while_idle = backend
        .get_meta("dream_last_run_ms")
        .await?
        .ok_or("missing dream_last_run_ms")?;
    assert_eq!(ts_while_idle, ts_after_first);

    // Recording new activity MUST trigger exactly one new cycle on the next idle tick.
    dreamer.record_activity();
    tokio::time::sleep(Duration::from_millis(120)).await;
    let ts_after_activity = backend
        .get_meta("dream_last_run_ms")
        .await?
        .ok_or("missing dream_last_run_ms")?;
    assert_ne!(ts_after_activity, ts_after_first);

    dreamer.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn conflict_resolution_clamps_valid_to_ms_against_date_only_inversion() -> TestResult {
    let dir = tempdir()?;
    let backend = SqliteBackend::open(dir.path().join("conflict_clamp.db")).await?;

    // 2026-04-06T00:00:00Z (date-only midnight) vs 2026-04-06T12:00:00Z (older fact) vs 15:00:00Z (newer ingestion).
    let midnight_ms = 1_775_433_600_000_i64;
    let noon_ms = midnight_ms + 12 * 3_600 * 1_000;
    let afternoon_ms = midnight_ms + 15 * 3_600 * 1_000;

    let m_older = backend
        .remember(write_input(
            "self/prefs",
            "User drinks espresso every morning.",
            MemoryOrigin::Extracted,
            noon_ms,
            &["Coffee"],
            &["preference"],
        ))
        .await?
        .memory;

    // Newer memory carries date-only `valid_from_ms = midnight_ms < noon_ms` (exact WarmObserver shape).
    let mut newer_in = write_input(
        "self/prefs",
        "User switched permanently from espresso to pour-over Ethiopian coffee.",
        MemoryOrigin::Extracted,
        afternoon_ms,
        &["Coffee"],
        &["preference"],
    );
    newer_in.valid_from_ms = Some(midnight_ms);
    let m_newer = backend.remember(newer_in).await?.memory;

    let cancel = CancelToken::new();
    let target = proto::InferenceTarget::Slot(proto::ModelSlot::Utility);
    let stats = run_conflict_resolution(
        &backend,
        &SemanticConflictGenerator,
        &target,
        afternoon_ms + 5_000,
        &cancel,
    )
    .await?;
    assert_eq!(stats.superseded, 1);

    let older_detail = backend
        .get_memory(&m_older.id)
        .await?
        .ok_or("missing older detail")?;
    assert!(!older_detail.memory.is_active());
    assert_eq!(
        older_detail.memory.superseded_by.as_deref(),
        Some(m_newer.id.as_str())
    );
    // Falls back to `newer.ingested_at_ms.max(older_start)` (`afternoon_ms`) instead of inverting to midnight!
    assert_eq!(older_detail.memory.valid_to_ms, Some(afternoon_ms));
    assert!(older_detail.memory.valid_to_ms >= older_detail.memory.valid_from_ms);

    backend.close().await?;
    Ok(())
}

#[test]
fn dream_parsers_tolerate_duplicate_json_keys() -> TestResult {
    let conflict = parse_conflict_response(
        r#"{"reasoning":"first","reasoning":"updated","is_hypothetical_or_question":false,"relation":"unrelated","relation":"supersede"}"#,
    )?;
    assert_eq!(conflict.relation, ConflictRelation::Supersede);

    let merge = parse_entity_merge_response(
        r#"{"reasoning":"check","same_entity":false,"same_entity":true,"canonical_id":"ent_1"}"#,
    )?;
    assert!(merge.same_entity);
    assert_eq!(merge.canonical_id.as_deref(), Some("ent_1"));

    let obs = parse_observation_response(
        r#"{"observation":"Pattern observed","tags":["old"],"tags":["rust","wal"],"entities":["SQLite"],"confidence":0.9}"#,
    )?;
    assert_eq!(obs.tags, vec!["rust", "wal"]);
    Ok(())
}
