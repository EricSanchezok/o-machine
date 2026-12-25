// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Live loopback `GatewayServer` end-to-end tests for the Phase 3 Cold Path `Dreamer`:
//! 1. Reasoning-first conflict supersession (hypothetical rejected, explicit protected, real
//!    update superseded & queryable via `include_historical = true`), reversible entity alias
//!    consolidation, observation clustering, diff-gated `StaticSlot` projection (`Foreground` vs
//!    `Bot` exposure isolation, `<= 16 KiB`), `memory.dream.completed` `SignalBus` broadcast,
//!    `memory.models`, `memory.model.{set,delete}`, and `memory.export`.
//! 2. `mode = sleep_only` deferred tape extraction executed cleanly on `memory.dream`.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kernel::bot::BotSender;
use kernel::capability::Caller;
use kernel::gateway::TokenPolicy;
use kernel::signal::{SignalRecv, SignalSubscription};
use om_ext_memory::{
    EmbeddingCalibration, MAX_PEER_PROFILES_SLOT_BYTES, MAX_SELF_PREFS_SLOT_BYTES,
    MAX_SELF_PRIVATE_SLOT_BYTES, MEMORY_INTERFACE_CONTRACT, MemoryBackend as _,
    MemoryControlClient as _, MemoryDreamRequest, MemoryExportRequest, MemoryKind,
    MemoryListRequest, MemoryMode, MemoryModelDeleteRequest, MemoryModelSetRequest, MemoryOrigin,
    MemoryRuntimeConfig, RerankerMode, SIGNAL_DREAM_COMPLETED, WriteMemoryInput,
};
use proto::AgentExposure;
use proto::ExtensionConfigSnapshot;
use proto::control::TimelineSubmitRequest;
use proto::event::{Part, Priority};
use proto::runtime::{LEGACY_MAX_SLOT_BYTES_PER_EXTENSION, MAX_SLOT_BYTES_PER_EXTENSION};
use proto::signal::{CustomSignal, Signal, SignalFilter};
use proto::{ExtensionId, ExtensionPermissions, PlaneAccess, SourceId};
use sdk::{ClientConfig, ExtensionHandler as _, OMachineClient};
use serde_json::json;
use tempfile::tempdir;

use crate::warm_path::next_ingested_signal;
use crate::{ColdPromptRouter, MemoryE2eHarness};

type TestResult = Result<(), Box<dyn Error>>;

async fn next_dream_signal(sub: &mut SignalSubscription) -> Result<CustomSignal, Box<dyn Error>> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err("timed out waiting for memory.dream.completed".into());
        }
        match tokio::time::timeout(remaining, sub.recv()).await? {
            SignalRecv::Signal(sig) => {
                if let Signal::Custom(custom) = sig.as_ref()
                    && custom.name == SIGNAL_DREAM_COMPLETED
                {
                    return Ok((**custom).clone());
                }
            }
            SignalRecv::Lagged { .. } => {}
            SignalRecv::Closed => return Err("signal bus closed unexpectedly".into()),
        }
    }
}

fn cold_router() -> ColdPromptRouter {
    Arc::new(|system: &str, user: &str| {
        if system.contains("evaluating bi-temporal memory conflicts") {
            if user.contains("espresso every morning") && user.contains("pour-over") {
                Ok(r#"{"reasoning":"Switched beverage preference","is_hypothetical_or_question":false,"relation":"supersede"}"#.to_owned())
            } else {
                Ok(r#"{"reasoning":"Compatible facts","is_hypothetical_or_question":false,"relation":"unrelated"}"#.to_owned())
            }
        } else if system.contains("consolidating canonical memory entities") {
            Ok(
                r#"{"reasoning":"Same project entity","same_entity":true,"canonical_id":""}"#
                    .to_owned(),
            )
        } else if system.contains("synthesizing higher-order memory observations") {
            Ok(r#"{"observation":"O-Machine prioritizes strict zero-unsafe Rust hygiene and deterministic gates.","tags":["rust","hygiene"],"entities":["O-Machine"],"confidence":0.95}"#.to_owned())
        } else if system.contains("compiling a standing mental model") {
            if user.contains("MODEL_SLUG: self_private") {
                Ok("## Private Profile\n- Lives in Shanghai and leads O-Machine architecture.\n- Emergency contact is Mom.".to_owned())
            } else if user.contains("MODEL_SLUG: peer_profiles") {
                Ok("## Key People\n- **Eric (`peer/eric`)**: Collaborator planning a Yunnan trip in late December.".to_owned())
            } else if user.contains("MODEL_SLUG: work_omachine") {
                Ok(
                    "## O-Machine Engineering\n- Zero unsafe Rust and strict clippy -D warnings."
                        .to_owned(),
                )
            } else {
                Ok("## Standing Preferences\n- Drinks pour-over coffee every morning.\n- Prefers concise Rust engineering explanations.".to_owned())
            }
        } else {
            Ok("{}".to_owned())
        }
    })
}

fn seed_write(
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
        stream_key: None,
        start_event_id: None,
        end_event_id: None,
        embedding: None,
        calibration: EmbeddingCalibration::default(),
    }
}

async fn seed_cold_path_memories(h: &MemoryE2eHarness, t0: i64) -> TestResult {
    h.backend
        .remember(seed_write(
            "self/private",
            "User lives in Shanghai and leads O-Machine architecture.",
            MemoryOrigin::Explicit,
            t0,
            &["Shanghai"],
            &["bio"],
        ))
        .await?;
    h.backend
        .remember(seed_write(
            "peer/eric",
            "Eric plans a Yunnan trip in late December and values concise festival reminders.",
            MemoryOrigin::Explicit,
            t0 + 1_000,
            &["Eric"],
            &["travel"],
        ))
        .await?;
    h.backend
        .remember(seed_write(
            "self/prefs",
            "User drinks espresso every morning.",
            MemoryOrigin::Extracted,
            t0 + 3_000,
            &["Coffee"],
            &["preference"],
        ))
        .await?;
    h.backend
        .remember(seed_write(
            "self/prefs",
            "User permanently switched from espresso to pour-over coffee.",
            MemoryOrigin::Extracted,
            t0 + 5_000,
            &["Coffee"],
            &["preference"],
        ))
        .await?;

    for i in 0..3_i64 {
        h.backend
            .remember(seed_write(
                "work/o-machine",
                &format!("O-Machine engineering rule #{i}: zero unsafe and clippy -D warnings."),
                MemoryOrigin::Extracted,
                t0 + 6_000 + i * 1_000,
                if i == 0 {
                    &["O-Machine"]
                } else {
                    &["O-Machine core"]
                },
                &["rust"],
            ))
            .await?;
    }
    Ok(())
}

#[tokio::test]
async fn extension_plane_e2e_cold_dreamer_conflicts_slots_exposure_diff_gate_and_export()
-> TestResult {
    let dir = tempdir()?;
    let cfg = MemoryRuntimeConfig {
        mode: MemoryMode::Auto,
        reranker: RerankerMode::Disabled,
        cluster_min_items: 3,
        ..MemoryRuntimeConfig::default()
    };
    let h = MemoryE2eHarness::start_with_full_pipeline(
        dir.path(),
        cfg,
        Some(Duration::from_millis(60)),
    )
    .await?;
    h.oracle.set_cold_router(cold_router());

    let signals = h.admin.signals().list().await?;
    assert!(signals.iter().any(|s| s.name == SIGNAL_DREAM_COMPLETED));
    let mut sig_sub = h
        .kernel
        .signals()
        .subscribe(SignalFilter::custom(["memory.*"]));

    seed_cold_path_memories(&h, 1_796_600_000_000).await?;

    let report = h.admin.memory_dream(&MemoryDreamRequest::default()).await?;
    assert_eq!(report.memories_superseded, 1);
    assert_eq!(report.entities_consolidated, 1);
    assert_eq!(report.observations_created, 1);
    assert_eq!(report.slots_updated, 3);

    let sig = next_dream_signal(&mut sig_sub).await?;
    assert_eq!(sig.payload["memories_superseded"].as_u64(), Some(1));
    assert_eq!(sig.payload["slots_updated"].as_u64(), Some(3));

    verify_live_static_slots_and_exposure(&h).await?;

    // Normal dirty recompile with unchanged Markdown -> 0 redundant `slot.put` writes!
    for mut m in h.backend.list_mental_models().await? {
        m.dirty = true;
        h.backend.save_mental_model(&m).await?;
    }
    let unchanged = h.admin.memory_dream(&MemoryDreamRequest::default()).await?;
    assert_eq!(unchanged.models_recompiled, 3);
    assert_eq!(unchanged.slots_updated, 0);

    // Forced dream (`force_compile = true`) republishes StaticSlots even when SHA-256 is unchanged.
    let forced = h
        .admin
        .memory_dream(&MemoryDreamRequest {
            ingest: false,
            force_compile: true,
        })
        .await?;
    assert_eq!(forced.models_recompiled, 3);
    assert_eq!(forced.slots_updated, 3);

    // Export with historical shows superseded memory and all three compiled mental models.
    let exported = h
        .admin
        .memory_export(&MemoryExportRequest {
            bank: None,
            include_historical: true,
            include_models: true,
        })
        .await?;
    assert_eq!(exported.historical_count, 1);
    assert_eq!(exported.models_count, 3);
    assert!(exported.markdown.contains("## Historical Memories"));
    assert!(exported.markdown.contains("superseded_by="));
    assert!(exported.markdown.contains("### `ext:memory:self_private`"));
    assert!(exported.markdown.contains("### `ext:memory:peer_profiles`"));

    h.shutdown().await;
    Ok(())
}

async fn verify_live_static_slots_and_exposure(h: &MemoryE2eHarness) -> TestResult {
    let kernel_slots = h.admin.slots().list().await?;
    let priv_slot = kernel_slots
        .iter()
        .find(|s| s.slot_id == "ext:memory:self_private")
        .ok_or("missing kernel slot ext:memory:self_private")?;
    let peer_slot = kernel_slots
        .iter()
        .find(|s| s.slot_id == "ext:memory:peer_profiles")
        .ok_or("missing kernel slot ext:memory:peer_profiles")?;
    let prefs_slot = kernel_slots
        .iter()
        .find(|s| s.slot_id == "ext:memory:self_prefs")
        .ok_or("missing kernel slot ext:memory:self_prefs")?;
    assert_eq!(priv_slot.exposure, AgentExposure::Foreground);
    assert_eq!(peer_slot.exposure, AgentExposure::Foreground);
    assert_eq!(prefs_slot.exposure, AgentExposure::Both);

    let models = h.admin.memory_models().await?;
    assert_eq!(models.models.len(), 3);
    assert_eq!(
        models.reserved_slot_bytes,
        MAX_SELF_PRIVATE_SLOT_BYTES + MAX_PEER_PROFILES_SLOT_BYTES + MAX_SELF_PREFS_SLOT_BYTES
    );
    assert!(models.total_slot_bytes > 0);
    assert!(models.total_slot_bytes <= MAX_SLOT_BYTES_PER_EXTENSION);

    // Foreground turn sees `self_private`, `peer_profiles`, and `self_prefs` in static `Zone 0`.
    h.oracle.push_turn(Vec::new());
    h.admin
        .timeline()
        .submit(&TimelineSubmitRequest {
            parts: vec![Part::text("Hello")],
            priority: Priority::High,
            source_kind: Some("cli".to_owned()),
            source_id: None,
            idempotency_key: Some("cold_slot_fg_1".to_owned()),
            reply_to: None,
            meta: serde_json::Map::new(),
        })
        .await?;
    let _ = h.wait_foreground_turns(1).await?;
    let fg_contexts = h.oracle.take_seen_contexts();
    assert!(
        fg_contexts.iter().any(|c| {
            c.contains("Lives in Shanghai")
                && c.contains("Yunnan trip")
                && c.contains("Drinks pour-over coffee")
        }),
        "Foreground must mount self_private, peer_profiles, and self_prefs StaticSlots"
    );

    // Specialist Bot turn sees `self_prefs` ONLY and NEVER `self_private` or `peer_profiles`!
    let bot = h
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            proto::control::BotSpawnRequest::new(
                "slot_check_bot",
                "Checks StaticSlot exposure boundary",
            ),
        )
        .await?;
    h.oracle.push_turn(Vec::new());
    h.kernel
        .bots()
        .talk(
            &BotSender::Agent(Caller::Foreground),
            &bot.id,
            vec![Part::text("Check preferences")],
            Priority::Normal,
            None,
        )
        .await?;
    let _ = h.wait_bot_idle(&bot.id, 1).await?;
    let bot_contexts = h.oracle.take_seen_contexts();
    assert!(
        bot_contexts
            .iter()
            .any(|c| c.contains("Drinks pour-over coffee")),
        "Bot should mount ext:memory:self_prefs (AgentExposure::Both)"
    );
    assert!(
        bot_contexts
            .iter()
            .all(|c| !c.contains("Lives in Shanghai") && !c.contains("Yunnan trip")),
        "Bot must NEVER receive Foreground-only ext:memory:self_private or ext:memory:peer_profiles"
    );
    Ok(())
}

#[tokio::test]
async fn extension_plane_e2e_sleep_only_defers_ingestion_until_memory_dream() -> TestResult {
    let dir = tempdir()?;
    let cfg = MemoryRuntimeConfig {
        mode: MemoryMode::SleepOnly,
        reranker: RerankerMode::Disabled,
        ..MemoryRuntimeConfig::default()
    };
    let h = MemoryE2eHarness::start_with_full_pipeline(
        dir.path(),
        cfg,
        Some(Duration::from_millis(40)),
    )
    .await?;
    h.oracle.set_cold_router(cold_router());

    h.oracle.push_turn(Vec::new());
    h.admin
        .timeline()
        .submit(&TimelineSubmitRequest {
            parts: vec![Part::text(
                "In sleep_only mode, remember that I prefer Rust over Python for daemons.",
            )],
            priority: Priority::High,
            source_kind: Some("cli".to_owned()),
            source_id: None,
            idempotency_key: Some("sleep_only_turn_1".to_owned()),
            reply_to: None,
            meta: serde_json::Map::new(),
        })
        .await?;
    let _ = h.wait_foreground_turns(1).await?;
    h.manager
        .observer()
        .ok_or("missing observer")?
        .flush_now()
        .await?;

    // Live chat under `sleep_only` makes ZERO Warm Path extraction calls.
    assert_eq!(h.oracle.seen_extraction_prompts(), Vec::<String>::new());
    assert!(h.backend.get_stream_cursor("foreground").await?.is_none());

    // Script extraction response & run `memory.dream` -> flushes Warm backlog + compiles slot!
    h.oracle.push_extraction_response(Ok(json!({
        "episode_summary": "User prefers Rust over Python for daemons.",
        "episode_tags": ["rust"],
        "memories": [
            {
                "content": "User prefers Rust over Python for long-running daemons.",
                "kind": "experience",
                "bank": "self/prefs",
                "tags": ["rust"]
            }
        ]
    })
    .to_string()));

    let report = h.admin.memory_dream(&MemoryDreamRequest::default()).await?;
    assert!(report.ingested_warm);
    assert_eq!(report.slots_updated, 1);
    assert!(h.backend.get_stream_cursor("foreground").await?.is_some());
    assert_eq!(
        h.admin
            .memory_list(&MemoryListRequest {
                bank: Some("self/prefs".to_owned()),
                ..MemoryListRequest::default()
            })
            .await?
            .total,
        1
    );

    let status = h.admin.memory_status().await?;
    assert!(status.last_dream_ms.is_some());
    assert_eq!(status.mental_models, 3);
    assert_eq!(status.mental_models_dirty, 0);

    h.shutdown().await;
    Ok(())
}

fn now_unix_ms() -> i64 {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(dur.as_millis()).unwrap_or(i64::MAX)
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn extension_plane_e2e_bot_signals_do_not_starve_dreamer_foreground_idle_timer() -> TestResult
{
    let dir = tempdir()?;
    let cfg = MemoryRuntimeConfig {
        mode: MemoryMode::SleepOnly,
        dream_idle_mins: 5,
        reranker: RerankerMode::Disabled,
        ..MemoryRuntimeConfig::default()
    };
    let h = MemoryE2eHarness::start_with_full_pipeline(
        dir.path(),
        cfg,
        Some(Duration::from_millis(40)),
    )
    .await?;
    h.oracle.set_cold_router(cold_router());
    let dreamer = Arc::clone(h.manager.dreamer().ok_or("missing dreamer")?);

    // Run one initial dream to clean seeded mental models and stamp `dream_last_run_ms`.
    h.admin.memory_dream(&MemoryDreamRequest::default()).await?;
    let t_initial = h
        .backend
        .get_meta("dream_last_run_ms")
        .await?
        .and_then(|v| v.parse::<i64>().ok())
        .ok_or("missing initial dream_last_run_ms")?;
    let idle_window_ms = 5 * 60_000_i64;

    // Baseline: idle tick with no new activity since `t_initial` does nothing.
    assert!(
        !dreamer
            .step_scheduled_tick_at(t_initial + idle_window_ms)
            .await?,
        "idle tick with no pending work must not run a dream cycle"
    );

    // 1. Background Bot traffic emits `EventAppended(Bot)` and `BotStatusChanged` signals,
    //    which mark pending Bot tape for SleepOnly consolidation WITHOUT resetting Foreground's
    //    idle timer (so `t_initial + 5m` still satisfies `dream_idle_mins = 5`).
    let bot = h
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            proto::control::BotSpawnRequest::new("noisy_bg_bot", "Background heartbeat worker"),
        )
        .await?;
    h.oracle.push_turn(Vec::new());
    h.kernel
        .bots()
        .talk(
            &BotSender::Agent(Caller::Foreground),
            &bot.id,
            vec![Part::text("Background cron heartbeat")],
            Priority::Normal,
            None,
        )
        .await?;
    let _ = h.wait_bot_idle(&bot.id, 1).await?;

    let bot_deadline = Instant::now() + Duration::from_secs(5);
    let mut bot_dream_ran = false;
    while Instant::now() < bot_deadline {
        if dreamer
            .step_scheduled_tick_at(t_initial + idle_window_ms)
            .await?
        {
            bot_dream_ran = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(
        bot_dream_ran,
        "Bot signals must mark pending Bot tape without starving Dreamer's Foreground idle timer"
    );

    // 2. Switch to Auto mode so `WarmObserver` deterministically signals once the live Foreground
    //    turn has passed through `MemoryManager::on_signal` (advancing Dreamer's activity timer).
    let mut sig_sub = h
        .kernel
        .signals()
        .subscribe(SignalFilter::custom(["memory.*"]));
    h.manager
        .on_config_changed(Arc::new(ExtensionConfigSnapshot {
            extension_id: "memory".to_owned(),
            schema_version: 1,
            revision: 1,
            values: BTreeMap::from([
                ("mode".to_owned(), json!("auto")),
                ("dream_idle_mins".to_owned(), json!(5)),
                ("reranker".to_owned(), json!("disabled")),
            ]),
            secrets: BTreeMap::new(),
        }))
        .await;
    h.manager
        .observer()
        .ok_or("missing observer")?
        .flush_now()
        .await?;

    let t_before_fg = now_unix_ms();
    h.oracle.push_turn(Vec::new());
    h.oracle.push_extraction_response(Ok(json!({
        "episode_summary": "Foreground activity test turn.",
        "episode_tags": ["testing"],
        "memories": [
            {
                "content": "User prefers deterministic clock-driven tests.",
                "kind": "experience",
                "bank": "self/prefs",
                "tags": ["testing"]
            }
        ]
    })
    .to_string()));
    h.admin
        .timeline()
        .submit(&TimelineSubmitRequest {
            parts: vec![Part::text("Hello Foreground")],
            priority: Priority::High,
            source_kind: Some("cli".to_owned()),
            source_id: None,
            idempotency_key: Some("dreamer_fg_activity_1".to_owned()),
            reply_to: None,
            meta: serde_json::Map::new(),
        })
        .await?;
    let _ = h.wait_foreground_turns(1).await?;
    let _ = next_ingested_signal(&mut sig_sub, "foreground").await?;
    let t_after_fg = now_unix_ms();

    // Backdate `dream_last_run_ms` well past cooldown so ONLY Foreground's updated activity
    // timestamp suppresses dreaming at `+2m`, while `+5m5s` runs the scheduled dream cleanly.
    h.backend
        .set_meta(
            "dream_last_run_ms",
            &(t_before_fg - 2 * idle_window_ms).to_string(),
        )
        .await?;
    assert!(
        !dreamer
            .step_scheduled_tick_at(t_before_fg + 120_000)
            .await?,
        "Foreground activity must advance Dreamer's idle timer and suppress premature dreaming"
    );
    assert!(
        dreamer
            .step_scheduled_tick_at(t_after_fg + idle_window_ms + 5_000)
            .await?,
        "scheduled dreaming must run once dream_idle_mins elapses after Foreground activity"
    );
    assert_eq!(h.backend.stats().await?.mental_models_dirty, 0);

    h.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn extension_plane_e2e_mental_model_set_delete_slot_sync_and_quota() -> TestResult {
    let dir = tempdir()?;
    let cfg = MemoryRuntimeConfig {
        mode: MemoryMode::ExplicitOnly,
        reranker: RerankerMode::Disabled,
        ..MemoryRuntimeConfig::default()
    };
    let h = MemoryE2eHarness::start_with_full_pipeline(
        dir.path(),
        cfg,
        Some(Duration::from_millis(40)),
    )
    .await?;
    h.oracle.set_cold_router(cold_router());

    // 1. Default 3 standing models reserve 14 KiB -> creating a 2 KiB custom model fits (`16 KiB`),
    //    and exceeding `16 KiB` rejects cleanly before mutating DB or slots.
    let created = h
        .admin
        .memory_model_set(&MemoryModelSetRequest {
            slug: "work_omachine".to_owned(),
            bank_pattern: Some("work/o-machine".to_owned()),
            exposure: Some(AgentExposure::Both),
            query_prompt: Some("Summarize O-Machine architectural invariants.".to_owned()),
            max_bytes: Some(2_048),
        })
        .await?;
    assert!(created.created);
    assert_eq!(created.reserved_slot_bytes, MAX_SLOT_BYTES_PER_EXTENSION);

    let over_quota = h
        .admin
        .memory_model_set(&MemoryModelSetRequest {
            slug: "overflow_model".to_owned(),
            bank_pattern: Some("work/other".to_owned()),
            exposure: None,
            query_prompt: Some("Should fail quota check.".to_owned()),
            max_bytes: Some(512),
        })
        .await;
    assert!(over_quota.is_err());

    verify_model_set_transitions_and_delete(&h).await?;
    verify_model_auth(&h).await?;
    verify_model_shrink_clamping(&h).await?;
    verify_orphan_reconcile_and_legacy_8k_host(&h).await?;

    h.shutdown().await;
    Ok(())
}

async fn verify_model_set_transitions_and_delete(h: &MemoryE2eHarness) -> TestResult {
    // Seed `work/o-machine` memory and compile -> live kernel slot appears with `Both` exposure.
    h.backend
        .remember(seed_write(
            "work/o-machine",
            "O-Machine enforces zero unsafe Rust and strict clippy -D warnings.",
            MemoryOrigin::Explicit,
            1_796_600_000_000,
            &["O-Machine"],
            &["rust"],
        ))
        .await?;
    let report = h.admin.memory_dream(&MemoryDreamRequest::default()).await?;
    assert_eq!(report.slots_updated, 1);
    let slot_before = h
        .admin
        .slots()
        .list()
        .await?
        .into_iter()
        .find(|s| s.slot_id == "ext:memory:work_omachine")
        .ok_or("missing compiled work_omachine kernel slot")?;
    assert_eq!(slot_before.exposure, AgentExposure::Both);

    // Exposure-only update tightens kernel slot synchronously without marking dirty.
    let tightened = h
        .admin
        .memory_model_set(&MemoryModelSetRequest {
            slug: "work_omachine".to_owned(),
            bank_pattern: None,
            exposure: Some(AgentExposure::Foreground),
            query_prompt: None,
            max_bytes: None,
        })
        .await?;
    assert!(!tightened.created && !tightened.model.dirty);
    let slot_after_tighten = h
        .admin
        .slots()
        .list()
        .await?
        .into_iter()
        .find(|s| s.slot_id == "ext:memory:work_omachine")
        .ok_or("missing tightened work_omachine slot")?;
    assert_eq!(slot_after_tighten.exposure, AgentExposure::Foreground);

    // Changing `bank_pattern` deletes the stale kernel slot immediately and marks dirty.
    let retargeted = h
        .admin
        .memory_model_set(&MemoryModelSetRequest {
            slug: "work_omachine".to_owned(),
            bank_pattern: Some("work/next".to_owned()),
            exposure: None,
            query_prompt: None,
            max_bytes: None,
        })
        .await?;
    assert!(retargeted.model.dirty && retargeted.model.compiled_md.is_empty());
    assert!(
        h.admin
            .slots()
            .list()
            .await?
            .iter()
            .all(|s| s.slot_id != "ext:memory:work_omachine")
    );

    // Recompile under `work/o-machine`, then delete -> removes both DB row and live kernel slot.
    let _ = h
        .admin
        .memory_model_set(&MemoryModelSetRequest {
            slug: "work_omachine".to_owned(),
            bank_pattern: Some("work/o-machine".to_owned()),
            exposure: None,
            query_prompt: None,
            max_bytes: None,
        })
        .await?;
    let _ = h.admin.memory_dream(&MemoryDreamRequest::default()).await?;
    assert!(
        h.admin
            .slots()
            .list()
            .await?
            .iter()
            .any(|s| s.slot_id == "ext:memory:work_omachine")
    );

    let deleted = h
        .admin
        .memory_model_delete(&MemoryModelDeleteRequest {
            slug: "work_omachine".to_owned(),
        })
        .await?;
    assert!(deleted.deleted && deleted.slot_deleted);
    assert_eq!(deleted.reserved_slot_bytes, 14_336);
    assert!(
        h.admin
            .slots()
            .list()
            .await?
            .iter()
            .all(|s| s.slot_id != "ext:memory:work_omachine")
    );
    Ok(())
}

async fn verify_model_auth(h: &MemoryE2eHarness) -> TestResult {
    // 2. Verify live `memory@1.1` contract advertisement and negotiated 16 KiB host quota.
    assert_eq!(h.manager.host_slot_quota(), MAX_SLOT_BYTES_PER_EXTENSION);
    let services = h.admin.runtime().controls().await?;
    let mem_svc = services
        .iter()
        .find(|s| s.namespace == "memory")
        .ok_or("missing memory control service")?;
    assert_eq!(
        mem_svc
            .interface
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some(MEMORY_INTERFACE_CONTRACT)
    );

    // 3. Peer extension (`Actor::Extension`) with `memory@1` control_call_interfaces can call
    //    read-only `memory.models` but is REJECTED on operator-only `memory.model.{set,delete}`.
    let mut peer_perms = ExtensionPermissions::minimal(ExtensionId::new("peer-ext")?);
    peer_perms
        .control_call_interfaces
        .insert("memory@1".to_owned());
    let peer_token = "tok_peer_ext_model_guard";
    h.kernel.gateway().set_memory_token(
        peer_token,
        TokenPolicy {
            source_id: SourceId::new("ext:peer-ext")?,
            label: Some("peer-ext".to_owned()),
            planes: PlaneAccess {
                data: false,
                control: true,
                extension: true,
            },
            extension: Some(peer_perms),
        },
    )?;
    let peer_client =
        OMachineClient::new(ClientConfig::new(h.admin.active_endpoint(), peer_token))?;
    assert_eq!(peer_client.memory_models().await?.models.len(), 3);
    let peer_set = peer_client
        .memory_model_set(&MemoryModelSetRequest {
            slug: "self_private".to_owned(),
            bank_pattern: None,
            exposure: Some(AgentExposure::Both),
            query_prompt: None,
            max_bytes: None,
        })
        .await;
    assert!(
        matches!(peer_set, Err(sdk::GatewayError::Unauthorized(_))),
        "peer extension must not mutate mental model exposure: {peer_set:?}"
    );
    let peer_del = peer_client
        .memory_model_delete(&MemoryModelDeleteRequest {
            slug: "self_private".to_owned(),
        })
        .await;
    assert!(
        matches!(peer_del, Err(sdk::GatewayError::Unauthorized(_))),
        "peer extension must not delete mental models: {peer_del:?}"
    );
    Ok(())
}

async fn verify_model_shrink_clamping(h: &MemoryE2eHarness) -> TestResult {
    // 4. Shrinking `max_bytes` below compiled length clamps the live kernel `StaticSlot` immediately.
    h.oracle
        .set_cold_router(Arc::new(|system: &str, user: &str| {
            if system.contains("compiling a standing mental model")
                && user.contains("MODEL_SLUG: self_private")
            {
                Ok(format!("## Private\n{}", "a".repeat(600)))
            } else {
                Ok("{}".to_owned())
            }
        }));
    h.backend
        .remember(seed_write(
            "self/private",
            "Long private narrative for shrink clamping test.",
            MemoryOrigin::Explicit,
            1_796_600_100_000,
            &[],
            &[],
        ))
        .await?;
    let _ = h.admin.memory_dream(&MemoryDreamRequest::default()).await?;
    let shrunk = h
        .admin
        .memory_model_set(&MemoryModelSetRequest {
            slug: "self_private".to_owned(),
            bank_pattern: None,
            exposure: None,
            query_prompt: None,
            max_bytes: Some(300),
        })
        .await?;
    assert!(shrunk.model.compiled_md.len() <= 300);
    assert!(shrunk.model.dirty);
    let live_shrunk = h
        .admin
        .slots()
        .list()
        .await?
        .into_iter()
        .find(|s| s.slot_id == "ext:memory:self_private")
        .ok_or("missing clamped self_private slot")?;
    assert!(live_shrunk.content.len() <= 300);
    Ok(())
}

async fn verify_orphan_reconcile_and_legacy_8k_host(h: &MemoryE2eHarness) -> TestResult {
    // 5. Orphan kernel slot deletion (when DB row absent) and `on_registered` reconciliation.
    let ext_client = OMachineClient::new(ClientConfig::new(
        h.admin.active_endpoint(),
        "tok_ext_memory_e2e",
    ))?;
    let _ = ext_client
        .slots()
        .put("orphan_slot", "stale orphan content")
        .await?;
    let orphan_del = h
        .admin
        .memory_model_delete(&MemoryModelDeleteRequest {
            slug: "orphan_slot".to_owned(),
        })
        .await?;
    assert!(!orphan_del.deleted && orphan_del.slot_deleted);

    let _ = ext_client
        .slots()
        .put("rollback_orphan", "left behind by rollback")
        .await?;
    let _ = ext_client.slots().delete("self_private").await?;
    h.manager.on_registered(2, true).await;
    let reconciled_slots = h.admin.slots().list().await?;
    assert!(
        reconciled_slots
            .iter()
            .all(|s| s.slot_id != "ext:memory:rollback_orphan"),
        "on_registered must sweep orphan ext:memory:* slots absent from SQLite"
    );
    assert!(
        reconciled_slots
            .iter()
            .any(|s| s.slot_id == "ext:memory:self_private"),
        "on_registered must restore missing compiled StaticSlots from SQLite"
    );

    // 6. Legacy 8 KiB host negotiation (`SlotQuota16k` absent): `memory.models` reports 8192 B,
    //    creating past 8192 B fails with upgrade hint, while shrinking an existing model succeeds.
    h.manager.on_session_features(3, &BTreeSet::new()).await;
    assert_eq!(
        h.manager.host_slot_quota(),
        LEGACY_MAX_SLOT_BYTES_PER_EXTENSION
    );
    assert_eq!(
        h.admin.memory_models().await?.max_slot_bytes,
        LEGACY_MAX_SLOT_BYTES_PER_EXTENSION
    );
    let legacy_over = h
        .admin
        .memory_model_set(&MemoryModelSetRequest {
            slug: "too_large_for_legacy".to_owned(),
            bank_pattern: Some("work/legacy".to_owned()),
            exposure: None,
            query_prompt: Some("Should fail on 8 KiB host.".to_owned()),
            max_bytes: Some(2_048),
        })
        .await;
    let Err(legacy_err) = legacy_over else {
        return Err("legacy 8 KiB host must reject exceeding 8192 B".into());
    };
    assert!(
        legacy_err.to_string().contains("8192"),
        "legacy 8 KiB host error must include live 8192 B diagnostic: {legacy_err}"
    );
    let legacy_shrink = h
        .admin
        .memory_model_set(&MemoryModelSetRequest {
            slug: "peer_profiles".to_owned(),
            bank_pattern: None,
            exposure: None,
            query_prompt: None,
            max_bytes: Some(2_048),
        })
        .await?;
    assert_eq!(
        legacy_shrink.max_slot_bytes,
        LEGACY_MAX_SLOT_BYTES_PER_EXTENSION
    );
    assert_eq!(legacy_shrink.model.max_bytes, 2_048);

    Ok(())
}
