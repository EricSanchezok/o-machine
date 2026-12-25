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
    MAX_OBSERVATION_PROMPT_BYTES, MemoryBackend as _, MemoryDreamRequest, MemoryError,
    MemoryExportRequest, MemoryKind, MemoryMode, MemoryOrigin, MemoryRecord, MemoryRuntimeConfig,
    MentalModelCompileOptions, MentalModelRecord, ObservationCluster, Result as MemoryResult,
    SLOT_PEER_PROFILES, SLOT_SELF_PREFS, SLOT_SELF_PRIVATE, SlotPublisher, SqliteBackend,
    TextGenerator, WriteMemoryInput, build_mental_model_request, build_observation_request,
    clamp_markdown_bytes, export_memory_markdown, parse_conflict_response,
    parse_entity_merge_response, parse_observation_response, run_conflict_resolution,
    run_entity_and_observation_consolidation, run_mental_model_compilation,
};
use proto::AgentExposure;
use proto::oracle::InferenceGenerateRequest;
use proto::runtime::{
    LEGACY_MAX_SLOT_BYTES_PER_EXTENSION, MAX_SLOT_BYTES_PER_EXTENSION, StaticSlot,
};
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
async fn mental_model_compiler_enforces_diff_gate_16kib_quota_deletion_and_export() -> TestResult {
    let dir = tempdir()?;
    let backend = Arc::new(SqliteBackend::open(dir.path().join("models.db")).await?);
    let t0 = 1_796_600_000_000_i64;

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
        MentalModelCompileOptions::new(t0 + 2_000),
        &cancel,
    )
    .await?;
    assert_eq!(
        (s1.models_recompiled, s1.slots_updated, s1.slots_deleted),
        (2, 2, 0)
    );
    // Already-empty `peer_profiles` clears `dirty` cleanly without inflating `models_recompiled` or `updated_at_ms`.
    let peer_model = backend
        .get_mental_model(SLOT_PEER_PROFILES)
        .await?
        .ok_or("missing peer_profiles")?;
    assert!(!peer_model.dirty);
    assert_eq!(peer_model.updated_at_ms, 0);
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

    verify_diff_gate_and_force_republish(
        backend.as_ref(),
        generator.as_ref(),
        slots.as_ref(),
        &target,
        t0,
        &cancel,
    )
    .await?;
    verify_export_and_slot_deletion(backend, generator, slots, pref_mem.id, t0).await
}

async fn verify_diff_gate_and_force_republish(
    backend: &SqliteBackend,
    generator: &QueueGenerator,
    slots: &RecordingSlotPublisher,
    target: &proto::InferenceTarget,
    t0: i64,
    cancel: &CancelToken,
) -> TestResult {
    // Pass 2 (`force_compile = false` on dirty models) returning identical Markdown -> ZERO redundant `slot.put`!
    for mut m in backend.list_mental_models().await? {
        m.dirty = true;
        backend.save_mental_model(&m).await?;
    }
    generator.push(Ok(
        "## Preferences\n- Concise Chinese explanations\n- Rust".to_owned()
    ));
    generator.push(Ok(
        "## Profile\n- Based in Shanghai, building O-Machine".to_owned()
    ));
    let s2 = run_mental_model_compilation(
        backend,
        generator,
        slots,
        target,
        MentalModelCompileOptions::new(t0 + 3_000),
        cancel,
    )
    .await?;
    assert_eq!((s2.models_recompiled, s2.slots_updated), (2, 0));
    assert_eq!(slots.puts().len(), 2);

    // Pass 3 (`force_compile = true`) returning identical Markdown -> DOES republish both StaticSlots!
    generator.push(Ok(
        "## Preferences\n- Concise Chinese explanations\n- Rust".to_owned()
    ));
    generator.push(Ok(
        "## Profile\n- Based in Shanghai, building O-Machine".to_owned()
    ));
    let s3 = run_mental_model_compilation(
        backend,
        generator,
        slots,
        target,
        MentalModelCompileOptions::new(t0 + 3_500).with_force_compile(true),
        cancel,
    )
    .await?;
    assert_eq!((s3.models_recompiled, s3.slots_updated), (2, 2));
    assert_eq!(slots.puts().len(), 4);
    Ok(())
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
        host_slot_quota: None,
        initial_config: MemoryRuntimeConfig::default(),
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
        host_slot_quota: None,
        initial_config: MemoryRuntimeConfig {
            mode: MemoryMode::SleepOnly,
            dream_idle_mins: 0,
            ..MemoryRuntimeConfig::default()
        },
    });

    // Run one initial cycle to clean seeded mental models and stamp `dream_last_run_ms`.
    dreamer.dream_now(MemoryDreamRequest::default()).await?;
    let ts_after_first: i64 = backend
        .get_meta("dream_last_run_ms")
        .await?
        .ok_or("missing dream_last_run_ms")?
        .parse()?;

    // Multiple idle ticks MUST NOT re-trigger `SleepOnly` dreaming when no new activity occurred.
    assert!(
        !dreamer
            .step_scheduled_tick_at(ts_after_first + 60_000)
            .await?
    );
    assert!(
        !dreamer
            .step_scheduled_tick_at(ts_after_first + 120_000)
            .await?
    );
    let ts_while_idle = backend
        .get_meta("dream_last_run_ms")
        .await?
        .ok_or("missing dream_last_run_ms")?;
    assert_eq!(ts_while_idle, ts_after_first.to_string());

    // Recording new activity MUST trigger exactly one new cycle on the next idle tick.
    dreamer.record_bot_activity();
    let expected_ts = ts_after_first + 180_000;
    assert!(dreamer.step_scheduled_tick_at(expected_ts).await?);
    let ts_after_activity = backend
        .get_meta("dream_last_run_ms")
        .await?
        .ok_or("missing dream_last_run_ms")?;
    assert_eq!(ts_after_activity, expected_ts.to_string());
    assert!(!dreamer.step_scheduled_tick_at(expected_ts + 60_000).await?);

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

fn now_unix_ms() -> i64 {
    let dur = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(dur.as_millis()).unwrap_or(i64::MAX)
}

#[tokio::test]
async fn dreamer_enforces_last_dream_ms_cooldown_and_honors_auto_daily_due() -> TestResult {
    let dir = tempdir()?;
    let backend = Arc::new(SqliteBackend::open(dir.path().join("cooldown.db")).await?);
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
        host_slot_quota: None,
        initial_config: MemoryRuntimeConfig {
            mode: MemoryMode::Auto,
            dream_idle_mins: 1,
            ..MemoryRuntimeConfig::default()
        },
    });
    let base_ms = now_unix_ms();

    // Seed 1 memory in `self/prefs` (marks `self_prefs` dirty) and stamp `dream_last_run_ms` 10s
    // before `t_cooldown` (while Foreground has already been idle for 2 min >= 1 min).
    backend
        .remember(write_input(
            "self/prefs",
            "User prefers compact diffs.",
            MemoryOrigin::Explicit,
            base_ms,
            &[],
            &["style"],
        ))
        .await?;
    let t_cooldown = base_ms + 120_000;
    backend
        .set_meta("dream_last_run_ms", &(t_cooldown - 10_000).to_string())
        .await?;

    // Foreground has been idle for 2 min (>= 1 min), yet `last_dream_ms` was 10s ago (< 60s):
    // idle cooldown MUST prevent thrashing!
    assert!(!dreamer.step_scheduled_tick_at(t_cooldown).await?);
    assert_eq!(generator.calls(), 0);

    // Once `last_dream_ms` ages past the 60s idle cooldown, the scheduled cycle runs once.
    generator.push(Ok("## Preferences\n- Compact diffs".to_owned()));
    assert!(dreamer.step_scheduled_tick_at(t_cooldown + 60_000).await?);
    assert_eq!(generator.calls(), 1);
    assert_eq!(backend.stats().await?.mental_models_dirty, 0);

    // `daily_due` in `Auto` mode triggers even when Foreground is active (`idle_ms == 0`) and
    // 0 dirty/recent items exist.
    dreamer.record_activity();
    let active_now_ms = now_unix_ms();
    let stale_daily = active_now_ms - 25 * 3_600 * 1_000;
    backend
        .set_meta("dream_last_run_ms", &stale_daily.to_string())
        .await?;
    assert!(
        dreamer.step_scheduled_tick_at(active_now_ms).await?,
        "expected Auto mode to honor 24h daily_due cycle"
    );
    let refreshed_ms = backend
        .get_meta("dream_last_run_ms")
        .await?
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0);
    assert!(
        refreshed_ms > stale_daily,
        "expected Auto mode daily_due cycle to advance dream_last_run_ms"
    );

    dreamer.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn dreamer_failure_backoff_suppresses_retries_and_resets_on_config_change() -> TestResult {
    assert_eq!(Dreamer::failure_backoff(0), Duration::from_mins(1));
    assert_eq!(Dreamer::failure_backoff(1), Duration::from_mins(5));
    assert_eq!(Dreamer::failure_backoff(2), Duration::from_mins(15));
    assert_eq!(Dreamer::failure_backoff(3), Duration::from_hours(1));
    assert_eq!(Dreamer::failure_backoff(10), Duration::from_hours(1));

    let dir = tempdir()?;
    let backend = Arc::new(SqliteBackend::open(dir.path().join("backoff.db")).await?);
    let generator = Arc::new(QueueGenerator::new(Vec::new()));
    let slots = Arc::new(RecordingSlotPublisher::default());
    let base_ms = now_unix_ms();

    backend
        .remember(write_input(
            "self/prefs",
            "User uses cargo clippy.",
            MemoryOrigin::Explicit,
            base_ms - 5_000,
            &[],
            &[],
        ))
        .await?;

    let cfg = MemoryRuntimeConfig {
        mode: MemoryMode::Auto,
        dream_idle_mins: 0,
        ..MemoryRuntimeConfig::default()
    };
    let dreamer = Dreamer::spawn(DreamerInit {
        omachine: None,
        backend: Arc::clone(&backend) as Arc<dyn om_ext_memory::MemoryBackend>,
        embedder: Arc::new(DisabledEmbedder),
        generator: Arc::clone(&generator) as Arc<dyn TextGenerator>,
        slots: Arc::clone(&slots) as Arc<dyn SlotPublisher>,
        observer: None,
        coordinator: None,
        host_slot_quota: None,
        initial_config: cfg.clone(),
    });

    // Tick 1 runs and fails (empty generator queue -> Transport error) and arms 60s backoff.
    let t1 = base_ms + 10_000;
    assert!(!dreamer.step_scheduled_tick_at(t1).await?);
    assert_eq!(generator.calls(), 1);

    // Subsequent ticks while in the 60s backoff MUST NOT re-invoke the failing generator.
    assert!(!dreamer.step_scheduled_tick_at(t1 + 30_000).await?);
    assert_eq!(generator.calls(), 1);

    // Config change resets failure backoff so the next tick retries cleanly.
    generator.push(Ok("## Preferences\n- Uses cargo clippy".to_owned()));
    dreamer.notify_config_changed(cfg);
    assert!(dreamer.step_scheduled_tick_at(t1 + 30_001).await?);
    assert_eq!(generator.calls(), 2);
    assert_eq!(backend.stats().await?.mental_models_dirty, 0);

    dreamer.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn mental_model_budget_zero_clears_dirty_flag_for_convergence() -> TestResult {
    let dir = tempdir()?;
    let backend = SqliteBackend::open(dir.path().join("budget_zero.db")).await?;
    let t0 = 1_796_600_000_000_i64;

    backend
        .remember(write_input(
            "self/prefs",
            "User prefers dark theme.",
            MemoryOrigin::Explicit,
            t0,
            &[],
            &[],
        ))
        .await?;
    backend
        .remember(write_input(
            "self/private",
            "User lives in Shanghai.",
            MemoryOrigin::Explicit,
            t0 + 1_000,
            &[],
            &[],
        ))
        .await?;

    // Consume 100% of `MAX_SLOT_BYTES_PER_EXTENSION` in clean `self_prefs`, leaving `self_private` dirty.
    let models = backend.list_mental_models().await?;
    let prefs = models
        .into_iter()
        .find(|m| m.slug == SLOT_SELF_PREFS)
        .ok_or("missing self_prefs model")?;
    backend
        .save_mental_model(&MentalModelRecord {
            compiled_md: "x".repeat(MAX_SLOT_BYTES_PER_EXTENSION),
            content_sha256: "full_quota_sha".to_owned(),
            dirty: false,
            updated_at_ms: t0 + 2_000,
            ..prefs
        })
        .await?;
    assert_eq!(backend.stats().await?.mental_models_dirty, 2);

    let generator = QueueGenerator::new(Vec::new());
    let slots = RecordingSlotPublisher::default();
    let cancel = CancelToken::new();
    let target = proto::InferenceTarget::Slot(proto::ModelSlot::Utility);
    let stats = run_mental_model_compilation(
        &backend,
        &generator,
        &slots,
        &target,
        MentalModelCompileOptions::new(t0 + 3_000),
        &cancel,
    )
    .await?;

    assert_eq!(generator.calls(), 0);
    assert_eq!(stats.models_recompiled, 0);
    assert_eq!(backend.stats().await?.mental_models_dirty, 0);
    backend.close().await?;
    Ok(())
}

#[tokio::test]
async fn conflict_resolution_persists_cursor_mid_batch_on_transient_error() -> TestResult {
    let dir = tempdir()?;
    let backend = SqliteBackend::open(dir.path().join("conflict_mid.db")).await?;
    let t0 = 1_796_600_000_000_i64;

    let _m0 = backend
        .remember(write_input(
            "self/prefs",
            "User drinks espresso every morning.",
            MemoryOrigin::Extracted,
            t0,
            &["Coffee"],
            &[],
        ))
        .await?
        .memory;
    let m1 = backend
        .remember(write_input(
            "self/prefs",
            "User drinks espresso at specialty cafes.",
            MemoryOrigin::Extracted,
            t0 + 1_000,
            &["Coffee"],
            &[],
        ))
        .await?
        .memory;
    let _m2 = backend
        .remember(write_input(
            "self/prefs",
            "User drinks espresso on rainy weekends.",
            MemoryOrigin::Extracted,
            t0 + 2_000,
            &["Coffee"],
            &[],
        ))
        .await?
        .memory;

    let generator = QueueGenerator::new(vec![
        Ok(r#"{"reasoning":"Distinct context","is_hypothetical_or_question":false,"relation":"unrelated"}"#.to_owned()),
        Err(MemoryError::Transport("simulated upstream 503".to_owned())),
    ]);
    let cancel = CancelToken::new();
    let target = proto::InferenceTarget::Slot(proto::ModelSlot::Utility);
    let res = run_conflict_resolution(&backend, &generator, &target, t0 + 5_000, &cancel).await;
    assert!(res.is_err());

    assert_eq!(
        backend.get_meta("dream_last_conflict_ms").await?,
        Some(format!("{}:{}", t0 + 1_000, m1.id))
    );
    backend.close().await?;
    Ok(())
}

#[tokio::test]
async fn consolidate_flushes_rejected_entity_pairs_immediately_before_error() -> TestResult {
    let dir = tempdir()?;
    let backend = SqliteBackend::open(dir.path().join("consolidate_mid.db")).await?;
    let embedder = DisabledEmbedder;
    let cancel = CancelToken::new();
    let target = proto::InferenceTarget::Slot(proto::ModelSlot::Utility);
    let t0 = 1_796_600_000_000_i64;

    for (idx, ent) in ["Alpha Node", "Alpha Node Core", "Beta Bus", "Beta Bus Core"]
        .into_iter()
        .enumerate()
    {
        backend
            .remember(write_input(
                "work/net",
                &format!("Architecture note about {ent} component #{idx}"),
                MemoryOrigin::Extracted,
                t0 + i64::try_from(idx).unwrap_or(0) * 1_000,
                &[ent],
                &[],
            ))
            .await?;
    }
    assert_eq!(backend.list_entity_alias_candidates(10).await?.len(), 2);

    let pair_gen = QueueGenerator::new(vec![
        Ok(
            r#"{"reasoning":"Different components","same_entity":false,"canonical_id":null}"#
                .to_owned(),
        ),
        Err(MemoryError::Transport("simulated 503".to_owned())),
    ]);
    let err = run_entity_and_observation_consolidation(
        &backend,
        &embedder,
        &pair_gen,
        5,
        &target,
        t0 + 5_000,
        &cancel,
    )
    .await;
    assert!(err.is_err());
    // Pair 1 rejection was flushed immediately before pair 2 failed.
    assert_eq!(backend.list_entity_alias_candidates(10).await?.len(), 1);
    backend.close().await?;
    Ok(())
}

#[tokio::test]
async fn consolidate_cools_down_persistently_malformed_observation_clusters() -> TestResult {
    let dir = tempdir()?;
    let backend = SqliteBackend::open(dir.path().join("obs_cooldown.db")).await?;
    let embedder = DisabledEmbedder;
    let cancel = CancelToken::new();
    let target = proto::InferenceTarget::Slot(proto::ModelSlot::Utility);
    let t0 = 1_796_600_000_000_i64;

    for i in 0..3_i64 {
        backend
            .remember(write_input(
                "work/flaky",
                &format!("Flaky cluster memory #{i} with distinct wording #{i}"),
                MemoryOrigin::Extracted,
                t0 + i * 1_000,
                &[],
                &["flaky"],
            ))
            .await?;
    }
    let bad_gen = QueueGenerator::new(vec![
        Ok("not json 1".to_owned()),
        Ok("not json 2".to_owned()),
        Ok("not json 3".to_owned()),
        Ok("should never be called while in cooldown".to_owned()),
    ]);
    for attempt in 0..4_i64 {
        let _ = run_entity_and_observation_consolidation(
            &backend,
            &embedder,
            &bad_gen,
            3,
            &target,
            t0 + 10_000 + attempt * 1_000,
            &cancel,
        )
        .await?;
    }
    assert_eq!(bad_gen.calls(), 3);

    // After 24h cooldown expires, cluster is retried cleanly and synthesizes successfully.
    let good_gen = QueueGenerator::new(vec![
        Ok(r#"{"observation":"Flaky memories consolidated after cooldown.","tags":["flaky"],"entities":[],"confidence":0.9}"#.to_owned()),
    ]);
    let recovered = run_entity_and_observation_consolidation(
        &backend,
        &embedder,
        &good_gen,
        3,
        &target,
        t0 + 25 * 3_600 * 1_000,
        &cancel,
    )
    .await?;
    assert_eq!(recovered.observations_created, 1);
    backend.close().await?;
    Ok(())
}

#[test]
fn observation_prompt_respects_utf8_byte_ceiling() {
    let t0 = 1_796_600_000_000_i64;
    let cjk_chunk = "中文多字节记忆内容测试边界截断安全。".repeat(45);
    let memories: Vec<MemoryRecord> = (0..20_i64)
        .map(|i| MemoryRecord {
            id: format!("mem_{i:04}"),
            bank: "work/o-machine".to_owned(),
            kind: MemoryKind::Experience,
            content: format!("记录#{i}: {cjk_chunk}"),
            tags: vec!["rust".to_owned()],
            origin: MemoryOrigin::Extracted,
            source_actor: "foreground".to_owned(),
            confidence: 0.9,
            access_count: 1,
            last_accessed_ms: None,
            valid_from_ms: Some(t0 + i * 1_000),
            valid_to_ms: None,
            superseded_by: None,
            ingested_at_ms: t0 + i * 1_000,
            episode_id: None,
            stream_key: None,
            start_event_id: None,
            end_event_id: None,
            has_embedding: false,
        })
        .collect();
    let cluster = ObservationCluster {
        bank: "work/o-machine".to_owned(),
        cluster_kind: "tag".to_owned(),
        cluster_key: "rust".to_owned(),
        memories,
    };
    let target = proto::InferenceTarget::Slot(proto::ModelSlot::Utility);
    let req = build_observation_request(&cluster, &target);
    let user = req.parts[0].as_text().unwrap_or_default();
    assert!(user.len() <= MAX_OBSERVATION_PROMPT_BYTES);
    assert!(user.contains("BANK: work/o-machine"));
    assert!(user.contains("SUPPORTING_MEMORIES:"));
}

#[test]
fn mental_model_prompt_includes_source_bank_for_wildcard_attribution() {
    let t0 = 1_796_600_000_000_i64;
    let model = MentalModelRecord {
        slug: SLOT_PEER_PROFILES.to_owned(),
        bank_pattern: "peer/*".to_owned(),
        exposure: AgentExposure::Foreground,
        query_prompt: "Group key people by bank.".to_owned(),
        max_bytes: 6_144,
        compiled_md: String::new(),
        content_sha256: String::new(),
        source_ids: Vec::new(),
        dirty: true,
        updated_at_ms: 0,
    };
    let memories = vec![MemoryRecord {
        id: "mem_p1".to_owned(),
        bank: "peer/eric".to_owned(),
        kind: MemoryKind::World,
        content: "Eric plans a late-December Yunnan trip.".to_owned(),
        tags: vec!["travel".to_owned()],
        origin: MemoryOrigin::Explicit,
        source_actor: "foreground".to_owned(),
        confidence: 1.0,
        access_count: 1,
        last_accessed_ms: None,
        valid_from_ms: Some(t0),
        valid_to_ms: None,
        superseded_by: None,
        ingested_at_ms: t0,
        episode_id: None,
        stream_key: None,
        start_event_id: None,
        end_event_id: None,
        has_embedding: false,
    }];
    let req = build_mental_model_request(
        &model,
        &memories,
        6_144,
        &proto::InferenceTarget::Slot(proto::ModelSlot::Utility),
    );
    let user = req.parts[0].as_text().unwrap_or_default();
    assert!(user.contains("| peer/eric | world | explicit]"));
}

#[tokio::test]
async fn mental_model_compilation_discards_stale_output_when_deleted_mid_generation() -> TestResult
{
    struct DeleteMidGenerationGenerator {
        backend: Arc<SqliteBackend>,
        slug: String,
    }

    #[async_trait]
    impl TextGenerator for DeleteMidGenerationGenerator {
        async fn generate(&self, _req: InferenceGenerateRequest) -> MemoryResult<String> {
            let _ = self.backend.delete_mental_model(&self.slug).await?;
            Ok("## Should Never Resurrect".to_owned())
        }
    }

    let dir = tempdir()?;
    let backend = Arc::new(SqliteBackend::open(dir.path().join("race_delete.db")).await?);
    let t0 = 1_796_600_000_000_i64;
    backend
        .remember(write_input(
            "peer/eric",
            "Eric lives in Shanghai.",
            MemoryOrigin::Explicit,
            t0,
            &["Eric"],
            &[],
        ))
        .await?;

    let generator = DeleteMidGenerationGenerator {
        backend: Arc::clone(&backend),
        slug: SLOT_PEER_PROFILES.to_owned(),
    };
    let slots = RecordingSlotPublisher::default();
    let cancel = CancelToken::new();
    let target = proto::InferenceTarget::Slot(proto::ModelSlot::Utility);

    let stats = run_mental_model_compilation(
        backend.as_ref(),
        &generator,
        &slots,
        &target,
        MentalModelCompileOptions::new(t0 + 1_000),
        &cancel,
    )
    .await?;

    assert_eq!(stats.models_recompiled, 0);
    assert_eq!(stats.slots_updated, 0);
    assert!(slots.puts().is_empty());
    assert!(
        backend
            .get_mental_model(SLOT_PEER_PROFILES)
            .await?
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn mental_model_concurrent_forget_during_compile_never_publishes_forgotten_memory()
-> TestResult {
    struct ForgetMidGenerationGenerator {
        backend: Arc<SqliteBackend>,
        forget_id: String,
        now_ms: i64,
    }

    #[async_trait]
    impl TextGenerator for ForgetMidGenerationGenerator {
        async fn generate(&self, _req: InferenceGenerateRequest) -> MemoryResult<String> {
            // Simulate concurrent `memory__forget` landing while LLM generation is awaiting.
            self.backend
                .forget(om_ext_memory::ForgetMemoryInput {
                    memory_id: self.forget_id.clone(),
                    now_ms: self.now_ms,
                    superseded_by: None,
                })
                .await?;
            Ok("## Stale Private Profile\n- Contains SECRET_FORGOTTEN_FACT".to_owned())
        }
    }

    let dir = tempdir()?;
    let backend = Arc::new(SqliteBackend::open(dir.path().join("race_forget.db")).await?);
    let t0 = 1_796_600_000_000_i64;
    let secret = backend
        .remember(write_input(
            "self/private",
            "User has SECRET_FORGOTTEN_FACT.",
            MemoryOrigin::Explicit,
            t0,
            &[],
            &[],
        ))
        .await?
        .memory;
    backend
        .remember(write_input(
            "self/private",
            "User works on O-Machine.",
            MemoryOrigin::Explicit,
            t0 + 1_000,
            &[],
            &[],
        ))
        .await?;

    let generator = ForgetMidGenerationGenerator {
        backend: Arc::clone(&backend),
        forget_id: secret.id,
        now_ms: t0 + 2_000,
    };
    let slots = RecordingSlotPublisher::default();
    let cancel = CancelToken::new();
    let target = proto::InferenceTarget::Slot(proto::ModelSlot::Utility);

    let stats = run_mental_model_compilation(
        backend.as_ref(),
        &generator,
        &slots,
        &target,
        MentalModelCompileOptions::new(t0 + 3_000),
        &cancel,
    )
    .await?;

    // Stale Markdown containing the forgotten secret MUST NOT be saved or published to Zone 0.
    assert_eq!(stats.models_recompiled, 0);
    assert_eq!(stats.slots_updated, 0);
    assert!(slots.puts().is_empty());
    let model = backend
        .get_mental_model(SLOT_SELF_PRIVATE)
        .await?
        .ok_or("missing self_private")?;
    assert!(
        model.dirty,
        "dirty flag must remain true so next Dreamer pass recompiles fresh state"
    );
    assert!(model.compiled_md.is_empty());

    // Subsequent Dreamer pass compiles fresh state cleanly without the forgotten memory.
    let fresh_gen = QueueGenerator::new(vec![Ok(
        "## Private Profile\n- Works on O-Machine".to_owned()
    )]);
    let s2 = run_mental_model_compilation(
        backend.as_ref(),
        &fresh_gen,
        &slots,
        &target,
        MentalModelCompileOptions::new(t0 + 4_000),
        &cancel,
    )
    .await?;
    assert_eq!((s2.models_recompiled, s2.slots_updated), (1, 1));
    assert!(!slots.puts()[0].content.contains("SECRET_FORGOTTEN_FACT"));
    Ok(())
}

#[tokio::test]
async fn mental_model_concurrent_remember_and_reconfigure_preserve_dirty_and_discard_stale()
-> TestResult {
    struct RememberAndReconfigGenerator {
        backend: Arc<SqliteBackend>,
        now_ms: i64,
    }

    #[async_trait]
    impl TextGenerator for RememberAndReconfigGenerator {
        async fn generate(&self, req: InferenceGenerateRequest) -> MemoryResult<String> {
            let user = req.parts[0].as_text().unwrap_or_default();
            if user.contains("MODEL_SLUG: self_private") {
                self.backend
                    .remember(write_input(
                        "self/private",
                        "Concurrent new private memory added mid-compile.",
                        MemoryOrigin::Explicit,
                        self.now_ms,
                        &[],
                        &[],
                    ))
                    .await?;
                Ok("## Stale Private".to_owned())
            } else {
                self.backend
                    .set_mental_model(
                        &om_ext_memory::MemoryModelSetRequest {
                            slug: SLOT_SELF_PREFS.to_owned(),
                            bank_pattern: None,
                            exposure: None,
                            query_prompt: Some("Updated prompt mid-compile.".to_owned()),
                            max_bytes: None,
                        },
                        MAX_SLOT_BYTES_PER_EXTENSION,
                    )
                    .await?;
                Ok("## Stale Prefs".to_owned())
            }
        }
    }

    let dir = tempdir()?;
    let backend = Arc::new(SqliteBackend::open(dir.path().join("race_remember.db")).await?);
    let t0 = 1_796_600_000_000_i64;
    backend
        .remember(write_input(
            "self/private",
            "Initial private fact.",
            MemoryOrigin::Explicit,
            t0,
            &[],
            &[],
        ))
        .await?;
    backend
        .remember(write_input(
            "self/prefs",
            "Initial prefs fact.",
            MemoryOrigin::Explicit,
            t0,
            &[],
            &[],
        ))
        .await?;

    let generator = RememberAndReconfigGenerator {
        backend: Arc::clone(&backend),
        now_ms: t0 + 1_000,
    };
    let slots = RecordingSlotPublisher::default();
    let cancel = CancelToken::new();
    let target = proto::InferenceTarget::Slot(proto::ModelSlot::Utility);

    let stats = run_mental_model_compilation(
        backend.as_ref(),
        &generator,
        &slots,
        &target,
        MentalModelCompileOptions::new(t0 + 2_000),
        &cancel,
    )
    .await?;

    assert_eq!((stats.models_recompiled, stats.slots_updated), (0, 0));
    assert!(slots.puts().is_empty());
    let priv_m = backend
        .get_mental_model(SLOT_SELF_PRIVATE)
        .await?
        .ok_or("missing self_private")?;
    assert!(priv_m.dirty && priv_m.compiled_md.is_empty());
    let prefs_m = backend
        .get_mental_model(SLOT_SELF_PREFS)
        .await?
        .ok_or("missing self_prefs")?;
    assert!(prefs_m.dirty && prefs_m.query_prompt == "Updated prompt mid-compile.");
    Ok(())
}

#[tokio::test]
async fn mental_model_legacy_8k_host_quota_clamps_all_seeded_models_fairly_without_overflow()
-> TestResult {
    let dir = tempdir()?;
    let backend = Arc::new(SqliteBackend::open(dir.path().join("legacy_8k.db")).await?);
    let t0 = 1_796_600_000_000_i64;

    for (bank, content) in [
        ("peer/alice", "Alice collaborates on O-Machine specs."),
        ("self/prefs", "User prefers concise Rust output."),
        ("self/private", "User lives in Shanghai."),
    ] {
        backend
            .remember(write_input(
                bank,
                content,
                MemoryOrigin::Explicit,
                t0,
                &[],
                &[],
            ))
            .await?;
    }

    // Every model returns a 6 KiB response (18 KiB raw) against a legacy 8 KiB host.
    let generator = QueueGenerator::new(vec![
        Ok("p".repeat(6_000)),
        Ok("f".repeat(2_000)),
        Ok("s".repeat(6_000)),
    ]);
    let slots = RecordingSlotPublisher::default();
    let cancel = CancelToken::new();
    let target = proto::InferenceTarget::Slot(proto::ModelSlot::Utility);

    let stats = run_mental_model_compilation(
        backend.as_ref(),
        &generator,
        &slots,
        &target,
        MentalModelCompileOptions::new(t0 + 1_000)
            .with_host_slot_quota(LEGACY_MAX_SLOT_BYTES_PER_EXTENSION),
        &cancel,
    )
    .await?;

    assert_eq!((stats.models_recompiled, stats.slots_updated), (3, 3));
    let puts = slots.puts();
    assert_eq!(puts.len(), 3);
    let total_bytes: usize = puts.iter().map(|s| s.content.len()).sum();
    assert!(
        total_bytes <= LEGACY_MAX_SLOT_BYTES_PER_EXTENSION,
        "legacy 8 KiB host aggregate slot bytes ({total_bytes}) must never exceed 8192 B"
    );
    // All 3 models including `self_private` receive proportional non-zero representation.
    assert!(puts.iter().all(|s| !s.content.is_empty()));
    assert_eq!(backend.stats().await?.mental_models_dirty, 0);
    Ok(())
}

#[tokio::test]
async fn mental_model_empty_bank_clear_toctou_preserves_concurrent_remember_dirty_flag()
-> TestResult {
    let dir = tempdir()?;
    let backend = SqliteBackend::open(dir.path().join("empty_toctou.db")).await?;
    let t0 = 1_796_600_000_000_i64;

    // Seed an existing compiled `self_private` whose bank is now empty, snapshot revision before
    // a concurrent `remember()` arrives.
    let before = backend
        .get_mental_model_with_revision(SLOT_SELF_PRIVATE)
        .await?
        .ok_or("missing self_private")?;
    backend
        .save_mental_model(&MentalModelRecord {
            compiled_md: "## Old Private".to_owned(),
            content_sha256: "old_sha".to_owned(),
            dirty: true,
            updated_at_ms: t0,
            ..before.model
        })
        .await?;
    let snap = backend
        .get_mental_model_with_revision(SLOT_SELF_PRIVATE)
        .await?
        .ok_or("missing self_private after save")?;

    // Concurrent `remember()` lands right after empty-bank check and bumps `revision`.
    backend
        .remember(write_input(
            "self/private",
            "Brand new private fact written concurrently.",
            MemoryOrigin::Explicit,
            t0 + 1_000,
            &[],
            &[],
        ))
        .await?;

    // Stale empty-bank clear with old `snap.revision` MUST return `Stale` and leave `dirty == true`.
    let cleared = MentalModelRecord {
        compiled_md: String::new(),
        content_sha256: String::new(),
        source_ids: Vec::new(),
        dirty: false,
        updated_at_ms: t0 + 2_000,
        ..snap.model
    };
    let outcome = backend
        .commit_mental_model_compilation(&cleared, snap.revision)
        .await?;
    assert_eq!(outcome, om_ext_memory::CommitMentalModelOutcome::Stale);
    let after = backend
        .get_mental_model(SLOT_SELF_PRIVATE)
        .await?
        .ok_or("missing self_private after stale clear")?;
    assert!(after.dirty);
    assert_eq!(after.compiled_md, "## Old Private");
    assert!(
        !backend
            .clear_mental_model_dirty_if_revision(SLOT_SELF_PRIVATE, snap.revision)
            .await?
    );
    Ok(())
}
