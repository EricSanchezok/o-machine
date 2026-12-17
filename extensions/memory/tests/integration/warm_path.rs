// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Live loopback `GatewayServer` end-to-end tests for the Phase 2 Warm Path `SignalBus` Observer:
//! 1. Foreground `send` + anti-echo (`ext_memory_memory__recall` stripped) + `EdgeKind::Causal`
//!    edge weaving + write-time dedup reinforcement + live `memory.ingested` `SignalBus` broadcast.
//! 2. Extension-owned Bot (`ext:social`) milestone hard ACL bank clamping + dynamic `memory.acl.set`.
//! 3. `explicit_only` / `sleep_only` zero-LLM guarantees, transient Oracle failure cursor
//!    preservation, and `on_signal_lagged(SignalChannel::Fact, _)` backlog catch-up.

use std::collections::BTreeMap;
use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use kernel::bot::BotSender;
use kernel::signal::{SignalRecv, SignalSubscription};
use om_ext_memory::{
    BankAclGrantInput, BankPermission, EdgeKind, MemoryAclSetRequest, MemoryBackend as _,
    MemoryControlClient as _, MemoryInspectRequest, MemoryKind, MemoryListRequest, MemoryMode,
    MemoryRememberRequest, MemoryRuntimeConfig, RerankerMode, SIGNAL_INGESTED, TOOL_RECALL,
};
use proto::capability::CapabilityCall;
use proto::control::TimelineSubmitRequest;
use proto::event::{Part, Priority, Source};
use proto::signal::{CustomSignal, Signal, SignalChannel, SignalFilter};
use proto::{BotId, ExtensionConfigSnapshot, SourceId};
use sdk::ExtensionHandler as _;
use serde_json::{Value, json};
use tempfile::tempdir;

use crate::MemoryE2eHarness;

type TestResult = Result<(), Box<dyn Error>>;

pub(crate) async fn next_ingested_signal(
    sub: &mut SignalSubscription,
    expected_stream: &str,
) -> Result<CustomSignal, Box<dyn Error>> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(
                format!("timed out waiting for memory.ingested ({expected_stream})").into(),
            );
        }
        match tokio::time::timeout(remaining, sub.recv()).await? {
            SignalRecv::Signal(sig) => {
                if let Signal::Custom(custom) = sig.as_ref()
                    && custom.name == SIGNAL_INGESTED
                    && custom.payload["stream_key"].as_str() == Some(expected_stream)
                {
                    return Ok((**custom).clone());
                }
            }
            SignalRecv::Lagged { .. } => {}
            SignalRecv::Closed => return Err("signal bus closed unexpectedly".into()),
        }
    }
}

fn auto_runtime_config() -> MemoryRuntimeConfig {
    MemoryRuntimeConfig {
        mode: MemoryMode::Auto,
        reranker: RerankerMode::Disabled,
        ..MemoryRuntimeConfig::default()
    }
}

async fn submit_fg_text(h: &MemoryE2eHarness, text: &str, key: &str) -> TestResult {
    h.admin
        .timeline()
        .submit(&TimelineSubmitRequest {
            parts: vec![Part::text(text)],
            priority: Priority::High,
            source_kind: Some("cli".to_owned()),
            source_id: None,
            idempotency_key: Some(key.to_owned()),
            reply_to: None,
            meta: serde_json::Map::new(),
        })
        .await?;
    Ok(())
}

async fn assert_bank_count(h: &MemoryE2eHarness, bank: &str, expected: u64) -> TestResult {
    let total = h
        .admin
        .memory_list(&MemoryListRequest {
            bank: Some(bank.to_owned()),
            ..MemoryListRequest::default()
        })
        .await?
        .total;
    assert_eq!(total, expected, "unexpected memory count for bank '{bank}'");
    Ok(())
}

async fn grant_bot_bank(
    h: &MemoryE2eHarness,
    bot_id: &BotId,
    bank_pattern: &str,
    permission: BankPermission,
) -> TestResult {
    h.admin
        .memory_acl_set(&MemoryAclSetRequest {
            bot_id: bot_id.clone(),
            grant: vec![BankAclGrantInput {
                bank_pattern: bank_pattern.to_owned(),
                permission,
            }],
            revoke: Vec::new(),
            replace_all: false,
            source: Some("e2e-test".to_owned()),
        })
        .await?;
    Ok(())
}

async fn patch_mode(h: &MemoryE2eHarness, revision: u64, mode: &str) {
    h.manager
        .on_config_changed(Arc::new(ExtensionConfigSnapshot {
            extension_id: "memory".to_owned(),
            schema_version: 1,
            revision,
            values: BTreeMap::from([("mode".to_owned(), Value::String(mode.to_owned()))]),
            secrets: BTreeMap::new(),
        }))
        .await;
}

#[tokio::test]
async fn extension_plane_e2e_warm_foreground_send_anti_echo_causal_dedup_and_signal() -> TestResult
{
    let dir = tempdir()?;
    let h = MemoryE2eHarness::start_with_warm_observer(
        dir.path(),
        auto_runtime_config(),
        Some(Duration::from_millis(60)),
    )
    .await?;

    let signals = h.admin.signals().list().await?;
    assert!(signals.iter().any(|s| s.name == SIGNAL_INGESTED));
    let mut sig_sub = h
        .kernel
        .signals()
        .subscribe(SignalFilter::custom(["memory.*"]));

    h.admin
        .memory_remember(&MemoryRememberRequest {
            content: "Helios roadmap baseline: storage uses bundled SQLite.".to_owned(),
            bank: Some("work/o-machine".to_owned()),
            kind: MemoryKind::World,
            tags: vec!["helios".to_owned()],
            entities: vec!["Helios".to_owned()],
            valid_from_ms: None,
            stream_key: None,
            start_event_id: None,
            end_event_id: None,
        })
        .await?;

    run_foreground_anti_echo_and_causal_turn(&h, &mut sig_sub).await?;
    verify_foreground_dedup_reinforcement(&h, &mut sig_sub).await?;

    h.shutdown().await;
    Ok(())
}

async fn run_foreground_anti_echo_and_causal_turn(
    h: &MemoryE2eHarness,
    sig_sub: &mut SignalSubscription,
) -> TestResult {
    h.oracle.push_turn(vec![
        CapabilityCall::new(
            "warm_fg_recall",
            h.tool_name(TOOL_RECALL),
            json!({ "query": "Helios roadmap" }),
        ),
        CapabilityCall::new(
            "warm_fg_send",
            "send",
            json!({
                "target": "cli:admin",
                "text": "Confirmed: enabling SQLite WAL mode for Helios."
            }),
        ),
    ]);
    h.oracle.push_turn(Vec::new());
    h.oracle.push_extraction_response(Ok(json!({
        "episode_summary": "Confirmed enabling SQLite WAL mode for Helios.",
        "episode_tags": ["helios", "sqlite"],
        "memories": [
            {
                "content": "Helios enabled SQLite WAL mode for concurrent reads.",
                "kind": "world",
                "bank": "work/o-machine",
                "tags": ["sqlite", "wal"],
                "entities": ["Helios", "SQLite"],
                "confidence": 0.95,
                "causal_links": []
            },
            {
                "content": "Enabling SQLite WAL mode eliminated read-write stalls during Warm Observer ingestion.",
                "kind": "experience",
                "bank": "work/o-machine",
                "tags": ["performance"],
                "entities": ["Helios"],
                "confidence": 0.9,
                "causal_links": [0]
            }
        ]
    })
    .to_string()));

    submit_fg_text(
        h,
        "Please enable SQLite WAL mode on Helios so warm extraction never blocks reads.",
        "warm_fg_turn_1",
    )
    .await?;

    let first_sig = next_ingested_signal(sig_sub, "foreground").await?;
    assert_eq!(first_sig.payload["created"].as_u64(), Some(2));
    assert_eq!(first_sig.payload["reinforced"].as_u64(), Some(0));
    let mem_ids: Vec<String> = serde_json::from_value(first_sig.payload["memory_ids"].clone())?;
    assert_eq!(mem_ids.len(), 2);

    let prompts = h.oracle.seen_extraction_prompts();
    assert_eq!(prompts.len(), 1);
    assert!(
        prompts[0]
            .contains("Assistant -> [target: cli:admin]: Confirmed: enabling SQLite WAL mode")
    );
    for forbidden in [
        "ext_memory_memory__recall",
        "Helios roadmap baseline: storage uses bundled SQLite.",
        "<recalled_memory",
    ] {
        assert!(!prompts[0].contains(forbidden));
    }

    let inspected = h
        .admin
        .memory_inspect(&MemoryInspectRequest {
            memory_id: mem_ids[0].clone(),
        })
        .await?;
    assert!(
        inspected
            .detail
            .edges
            .iter()
            .any(|e| e.edge_kind == EdgeKind::Causal && e.dst_id == mem_ids[1])
    );
    let status = h.admin.memory_status().await?;
    assert_eq!(
        (
            status.episodes,
            status.cursors_tracked,
            status.active_memories
        ),
        (1, 1, 3)
    );
    Ok(())
}

async fn verify_foreground_dedup_reinforcement(
    h: &MemoryE2eHarness,
    sig_sub: &mut SignalSubscription,
) -> TestResult {
    h.oracle.push_turn(Vec::new());
    h.oracle.push_extraction_response(Ok(json!({
        "episode_summary": "Reaffirmed SQLite WAL choice.",
        "episode_tags": ["helios"],
        "memories": [
            {
                "content": "Helios enabled SQLite WAL mode for concurrent reads.",
                "kind": "world",
                "bank": "work/o-machine",
                "tags": ["sqlite"],
                "entities": ["Helios"],
                "confidence": 0.95
            }
        ]
    })
    .to_string()));
    submit_fg_text(
        h,
        "Just reiterating that Helios enabled SQLite WAL mode.",
        "warm_fg_turn_2",
    )
    .await?;

    let second_sig = next_ingested_signal(sig_sub, "foreground").await?;
    assert_eq!(second_sig.payload["created"].as_u64(), Some(0));
    assert_eq!(second_sig.payload["reinforced"].as_u64(), Some(1));
    assert_eq!(h.admin.memory_status().await?.active_memories, 3);
    Ok(())
}

#[tokio::test]
async fn extension_plane_e2e_warm_bot_milestone_hard_acl_clamping_and_dynamic_grant() -> TestResult
{
    let dir = tempdir()?;
    let h = MemoryE2eHarness::start_with_warm_observer(
        dir.path(),
        auto_runtime_config(),
        Some(Duration::from_millis(40)),
    )
    .await?;
    let mut sig_sub = h
        .kernel
        .signals()
        .subscribe(SignalFilter::custom(["memory.*"]));

    let ext_social = BotSender::Extension(Source::new(SourceId::new("ext:social")?, "extension"));
    let bot = h
        .kernel
        .bots()
        .spawn(
            &ext_social,
            proto::control::BotSpawnRequest::new(
                "social_warm_bot",
                "Handles external Alice community threads",
            ),
        )
        .await?;
    let bot_stream = format!("bot:{}", bot.id);
    let bot_bank = format!("bot/{}", bot.id);
    grant_bot_bank(&h, &bot.id, "share/public", BankPermission::Read).await?;

    h.oracle.push_turn(Vec::new());
    h.oracle.push_extraction_response(Ok(json!({
        "episode_summary": "Bot replied to Alice thread.",
        "episode_tags": ["alice"],
        "memories": [
            {"content": "Attempted write into forbidden self/private bank.", "kind": "world", "bank": "self/private"},
            {"content": "Attempted write into read-only share/public bank.", "kind": "experience", "bank": "share/public"}
        ]
    })
    .to_string()));
    h.kernel
        .bots()
        .talk(
            &ext_social,
            &bot.id,
            vec![Part::text("Alice asked about O-Machine release notes.")],
            Priority::Normal,
            None,
        )
        .await?;

    let _ = h.wait_bot_idle(&bot.id, 1).await?;
    let sig1 = next_ingested_signal(&mut sig_sub, &bot_stream).await?;
    assert_eq!(sig1.payload["created"].as_u64(), Some(2));
    assert_bank_count(&h, "self/*", 0).await?;
    assert_bank_count(&h, "share/public", 0).await?;
    assert_bank_count(&h, &bot_bank, 2).await?;

    grant_bot_bank(&h, &bot.id, "peer/alice", BankPermission::ReadWrite).await?;
    h.oracle.push_turn(Vec::new());
    h.oracle.push_extraction_response(Ok(json!({
        "episode_summary": "Recorded Alice preference into granted peer bank.",
        "episode_tags": ["alice"],
        "memories": [
            {"content": "Alice prefers concise technical changelog summaries.", "kind": "experience", "bank": "peer/alice"}
        ]
    })
    .to_string()));
    h.kernel
        .bots()
        .talk(
            &ext_social,
            &bot.id,
            vec![Part::text(
                "Alice said she prefers short technical bullet points.",
            )],
            Priority::Normal,
            None,
        )
        .await?;

    let sig2 = next_ingested_signal(&mut sig_sub, &bot_stream).await?;
    assert_eq!(sig2.payload["created"].as_u64(), Some(1));
    assert_bank_count(&h, "peer/alice", 1).await?;

    h.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn extension_plane_e2e_warm_modes_transient_failure_cursor_and_signal_lagged() -> TestResult {
    let dir = tempdir()?;
    let explicit_cfg = MemoryRuntimeConfig {
        mode: MemoryMode::ExplicitOnly,
        reranker: RerankerMode::Disabled,
        ..MemoryRuntimeConfig::default()
    };
    let h = MemoryE2eHarness::start_with_warm_observer(
        dir.path(),
        explicit_cfg,
        Some(Duration::from_millis(40)),
    )
    .await?;
    let observer = Arc::clone(h.manager.observer().ok_or("missing warm observer")?);

    h.oracle.push_turn(Vec::new());
    submit_fg_text(
        &h,
        "Remember that I use Neovim for Rust editing.",
        "warm_mode_1",
    )
    .await?;
    let _ = h.wait_foreground_turns(1).await?;
    observer.flush_now().await?;
    assert_eq!(h.oracle.seen_extraction_prompts(), Vec::<String>::new());
    assert!(h.backend.get_stream_cursor("foreground").await?.is_none());

    patch_mode(&h, 1, "sleep_only").await;
    h.oracle.push_turn(Vec::new());
    submit_fg_text(
        &h,
        "I also use Cargo nextest on large Rust workspaces.",
        "warm_mode_2",
    )
    .await?;
    let _ = h.wait_foreground_turns(2).await?;
    observer.flush_now().await?;
    assert_eq!(h.oracle.seen_extraction_prompts(), Vec::<String>::new());

    // Transient Oracle failure under `auto` MUST preserve `stream_cursors`.
    h.oracle
        .push_extraction_response(Err("simulated transient upstream 503".to_owned()));
    h.oracle
        .push_extraction_response(Err("simulated transient upstream 503".to_owned()));
    patch_mode(&h, 2, "auto").await;
    assert!(observer.flush_now().await.is_err());
    assert!(h.backend.get_stream_cursor("foreground").await?.is_none());
    assert_eq!(h.admin.memory_status().await?.active_memories, 0);

    // Recover Oracle & simulate Fact SignalLagged -> catches up both missed turns via `event.list`.
    let mut sig_sub = h
        .kernel
        .signals()
        .subscribe(SignalFilter::custom(["memory.*"]));
    h.oracle.push_extraction_response(Ok(json!({
        "episode_summary": "Caught up editor and Rust testing preferences after lag.",
        "episode_tags": ["rust", "tooling"],
        "memories": [
            {
                "content": "User edits Rust with Neovim and runs Cargo nextest on large workspaces.",
                "kind": "experience",
                "bank": "self/prefs",
                "tags": ["rust", "neovim"]
            }
        ]
    })
    .to_string()));
    h.manager.on_signal_lagged(SignalChannel::Fact, 5).await;

    let _ = next_ingested_signal(&mut sig_sub, "foreground").await?;

    let cursor = h
        .backend
        .get_stream_cursor("foreground")
        .await?
        .ok_or("expected foreground cursor to advance after SignalLagged catch-up")?;
    assert!(cursor.last_event_id >= 4);
    assert_eq!(h.admin.memory_status().await?.active_memories, 1);
    let last_prompt = h
        .oracle
        .seen_extraction_prompts()
        .last()
        .cloned()
        .unwrap_or_default();
    assert!(last_prompt.contains("Neovim") && last_prompt.contains("Cargo nextest"));

    h.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn extension_plane_e2e_warm_poison_pill_parse_error_caps_retries_and_advances_cursor()
-> TestResult {
    let dir = tempdir()?;
    let h = MemoryE2eHarness::start_with_warm_observer(
        dir.path(),
        auto_runtime_config(),
        Some(Duration::from_secs(60)),
    )
    .await?;
    let observer = Arc::clone(h.manager.observer().ok_or("missing warm observer")?);

    h.oracle.push_turn(Vec::new());
    submit_fg_text(
        &h,
        "Poison pill test turn: explain distributed Raft log compaction.",
        "warm_poison_1",
    )
    .await?;
    let _ = h.wait_foreground_turns(1).await?;

    // Three consecutive unparseable extraction outputs: first 2 fail preserving cursor,
    // 3rd hits MAX_PARSE_RETRIES_PER_SPAN, records a skipped episode, and advances cursor cleanly.
    h.oracle
        .push_extraction_response(Ok("definitely not json 1".to_owned()));
    h.oracle
        .push_extraction_response(Ok("definitely not json 2".to_owned()));
    h.oracle
        .push_extraction_response(Ok("definitely not json 3".to_owned()));

    assert!(observer.flush_now().await.is_err());
    assert!(h.backend.get_stream_cursor("foreground").await?.is_none());
    assert!(observer.flush_now().await.is_err());
    assert!(h.backend.get_stream_cursor("foreground").await?.is_none());
    observer.flush_now().await?;
    let cursor_after_skip = h
        .backend
        .get_stream_cursor("foreground")
        .await?
        .ok_or("expected cursor to advance after poison-pill retry cap")?;
    assert!(cursor_after_skip.last_event_id >= 1);

    // Subsequent valid turn ingests cleanly without being stuck behind the poison pill.
    h.oracle.push_turn(Vec::new());
    h.oracle.push_extraction_response(Ok(json!({
        "episode_summary": "Captured clean post-poison memory.",
        "episode_tags": ["raft"],
        "memories": [
            {
                "content": "Team chose Raft snapshots every 10k log entries.",
                "kind": "world",
                "bank": "work/consensus",
                "tags": ["raft"]
            }
        ]
    })
    .to_string()));
    submit_fg_text(
        &h,
        "We decided to snapshot Raft logs every 10k entries.",
        "warm_poison_2",
    )
    .await?;
    let _ = h.wait_foreground_turns(2).await?;
    observer.flush_now().await?;
    assert_bank_count(&h, "work/consensus", 1).await?;

    h.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn extension_plane_e2e_warm_observer_arms_on_standalone_event_append() -> TestResult {
    use proto::control::{EventAppendRequest, EventAppendRole};

    let dir = tempdir()?;
    let h = MemoryE2eHarness::start_with_warm_observer(
        dir.path(),
        auto_runtime_config(),
        Some(Duration::from_millis(40)),
    )
    .await?;
    let mut sig_sub = h
        .kernel
        .signals()
        .subscribe(SignalFilter::custom(["memory.*"]));

    h.oracle.push_extraction_response(Ok(json!({
        "episode_summary": "Captured voice preference without waking Foreground.",
        "episode_tags": ["travel"],
        "memories": [
            {
                "content": "User never wants aisle seats on flights.",
                "kind": "experience",
                "bank": "self/prefs",
                "tags": ["travel", "flights"]
            }
        ]
    })
    .to_string()));

    // Passively append a recorded voice exchange directly onto Timeline::Foreground (0 Foreground turns).
    let receipt = h
        .admin
        .timeline()
        .append(&EventAppendRequest {
            timeline: "foreground".to_owned(),
            role: EventAppendRole::User,
            parts: vec![Part::text(
                "User: Never book aisle seats on flights.\nAssistant: Got it, noted.",
            )],
            source_kind: Some("voice".to_owned()),
            source_id: Some(SourceId::new("ext:voice")?),
            interrupted: false,
            idempotency_key: Some("voice-standalone-1".to_owned()),
            reply_to: None,
            meta: proto::Map::new(),
        })
        .await?;
    assert!(receipt.created);

    // Without any Foreground turn running or manual flush, WarmObserver must arm debounce from
    // `Signal::EventAppended { standalone: true }` and ingest the preference automatically.
    let sig = next_ingested_signal(&mut sig_sub, "foreground").await?;
    assert_eq!(sig.payload["created"].as_u64(), Some(1));
    assert_bank_count(&h, "self/prefs", 1).await?;
    assert_eq!(h.oracle.seen_extraction_prompts().len(), 1);

    h.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn extension_plane_e2e_warm_bot_idle_debounce_coalesces_burst_and_closed_flushes_immediately()
-> TestResult {
    verify_bot_idle_burst_coalescing().await?;
    verify_bot_closed_urgent_flush().await
}

async fn verify_bot_idle_burst_coalescing() -> TestResult {
    // 1. Rapid `Idle -> Running -> Idle` burst within the debounce window coalesces into ONE extraction.
    let dir1 = tempdir()?;
    let h1 = MemoryE2eHarness::start_with_warm_observer(
        dir1.path(),
        auto_runtime_config(),
        Some(Duration::from_millis(1_500)),
    )
    .await?;
    let mut sig_sub1 = h1
        .kernel
        .signals()
        .subscribe(SignalFilter::custom(["memory.*"]));
    let fg_sender = BotSender::Agent(kernel::capability::Caller::Foreground);
    let bot1 = h1
        .kernel
        .bots()
        .spawn(
            &fg_sender,
            proto::control::BotSpawnRequest::new("burst_bot", "Coalesces rapid turns"),
        )
        .await?;
    let bot1_stream = format!("bot:{}", bot1.id);

    h1.oracle.push_extraction_response(Ok(json!({
        "episode_summary": "Coalesced both rapid Kestrel turns.",
        "episode_tags": ["kestrel"],
        "memories": [
            {"content": "Burst bot tuned Kestrel router and zero-copy buffer pool.", "kind": "experience", "bank": format!("bot/{}", bot1.id)}
        ]
    })
    .to_string()));

    h1.oracle.push_turn(Vec::new());
    h1.kernel
        .bots()
        .talk(
            &fg_sender,
            &bot1.id,
            vec![Part::text("First rapid bot message about Kestrel router.")],
            Priority::Normal,
            None,
        )
        .await?;
    let _ = h1.wait_bot_idle(&bot1.id, 1).await?;

    // Second turn arrives immediately before the 1500ms debounce elapses -> slides deadline!
    h1.oracle.push_turn(Vec::new());
    h1.kernel
        .bots()
        .talk(
            &fg_sender,
            &bot1.id,
            vec![Part::text(
                "Second rapid bot message about Kestrel zero-copy buffer pool.",
            )],
            Priority::Normal,
            None,
        )
        .await?;
    let _ = h1.wait_bot_idle(&bot1.id, 2).await?;

    let sig1 = next_ingested_signal(&mut sig_sub1, &bot1_stream).await?;
    assert_eq!(sig1.payload["created"].as_u64(), Some(1));
    let prompts1 = h1.oracle.seen_extraction_prompts();
    assert_eq!(
        prompts1.len(),
        1,
        "expected rapid bot turns to coalesce into a single extraction call"
    );
    assert!(
        prompts1[0].contains("First rapid bot message")
            && prompts1[0].contains("Second rapid bot message"),
        "single coalesced extraction prompt must contain both turns"
    );
    h1.shutdown().await;
    Ok(())
}

async fn verify_bot_closed_urgent_flush() -> TestResult {
    // 2. Terminal `BotStatus::Closed` bypasses a long idle debounce and flushes immediately.
    let dir2 = tempdir()?;
    let h2 = MemoryE2eHarness::start_with_warm_observer(
        dir2.path(),
        auto_runtime_config(),
        Some(Duration::from_secs(30)),
    )
    .await?;
    let mut sig_sub2 = h2
        .kernel
        .signals()
        .subscribe(SignalFilter::custom(["memory.*"]));
    let fg_sender = BotSender::Agent(kernel::capability::Caller::Foreground);
    let bot2 = h2
        .kernel
        .bots()
        .spawn(
            &fg_sender,
            proto::control::BotSpawnRequest::new("closing_bot", "Flushes immediately on close"),
        )
        .await?;
    let bot2_stream = format!("bot:{}", bot2.id);

    h2.oracle.push_turn(Vec::new());
    h2.oracle.push_extraction_response(Ok(json!({
        "episode_summary": "Flushed urgently upon bot close.",
        "episode_tags": ["close"],
        "memories": [
            {"content": "Closing bot completed final migration check.", "kind": "experience", "bank": format!("bot/{}", bot2.id)}
        ]
    })
    .to_string()));
    h2.kernel
        .bots()
        .talk(
            &fg_sender,
            &bot2.id,
            vec![Part::text("Run final migration check before closing.")],
            Priority::Normal,
            None,
        )
        .await?;
    let _ = h2.wait_bot_idle(&bot2.id, 1).await?;

    let close_started = tokio::time::Instant::now();
    h2.kernel.bots().close(&bot2.id).await?;
    let sig2 = next_ingested_signal(&mut sig_sub2, &bot2_stream).await?;
    assert_eq!(sig2.payload["created"].as_u64(), Some(1));
    assert!(
        close_started.elapsed() < Duration::from_secs(10),
        "BotStatus::Closed must flush urgently without waiting for the 30s idle debounce"
    );
    h2.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn extension_plane_e2e_warm_bot_prefers_async_refined_status_note_from_bot_record()
-> TestResult {
    use kernel::store::BotStatus;
    use proto::signal::Signal;

    let dir = tempdir()?;
    let h = MemoryE2eHarness::start_with_warm_observer(
        dir.path(),
        auto_runtime_config(),
        Some(Duration::from_secs(30)),
    )
    .await?;
    let mut sig_sub = h
        .kernel
        .signals()
        .subscribe(SignalFilter::custom(["memory.*"]));
    let fg_sender = BotSender::Agent(kernel::capability::Caller::Foreground);
    let bot = h
        .kernel
        .bots()
        .spawn(
            &fg_sender,
            proto::control::BotSpawnRequest::new("note_bot", "Refines status_note asynchronously"),
        )
        .await?;
    let bot_stream = format!("bot:{}", bot.id);

    h.oracle.push_turn(Vec::new());
    h.oracle.push_extraction_response(Ok(json!({
        "episode_summary": "Captured refined status_note.",
        "episode_tags": ["notes"],
        "memories": [
            {"content": "Note bot delivered refined summary.", "kind": "experience", "bank": format!("bot/{}", bot.id)}
        ]
    })
    .to_string()));
    h.kernel
        .bots()
        .talk(
            &fg_sender,
            &bot.id,
            vec![Part::text("Run audit and refine status note.")],
            Priority::Normal,
            None,
        )
        .await?;
    let _ = h.wait_bot_idle(&bot.id, 1).await?;

    // Simulate async `utility_model` refinement arriving during the idle debounce window via
    // `BotStore::update_status_note` + `Signal::BotUpdated` (without a duplicate `BotStatusChanged`).
    let idle_rec = h
        .kernel
        .bots()
        .get(&bot.id)
        .await?
        .ok_or("missing note_bot")?;
    let initial_note = idle_rec
        .status_note
        .as_deref()
        .ok_or("missing initial status_note")?;
    let refined_note = "Refined async utility summary: all 12 checks passed.";
    assert!(
        h.bundle
            .bots
            .update_status_note(&bot.id, BotStatus::Idle, initial_note, refined_note)
            .await?
    );
    let updated_rec = h
        .kernel
        .bots()
        .get(&bot.id)
        .await?
        .ok_or("missing updated note_bot")?;
    h.kernel.signals().publish_fact_with(|| Signal::BotUpdated {
        bot: Box::new(kernel::store::BotSummary::from(&updated_rec)),
    });
    h.manager
        .observer()
        .ok_or("missing warm observer")?
        .flush_now()
        .await?;

    let sig = next_ingested_signal(&mut sig_sub, &bot_stream).await?;
    assert_eq!(sig.payload["created"].as_u64(), Some(1));
    let prompts = h.oracle.seen_extraction_prompts();
    assert_eq!(prompts.len(), 1);
    assert!(
        prompts[0].contains(refined_note),
        "WarmObserver must prefer live persisted refined status_note over cached pre-refinement fallback, got: {}",
        prompts[0]
    );
    h.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn extension_plane_e2e_sleep_only_bot_failure_in_flush_for_dream_does_not_spin() -> TestResult
{
    let dir = tempdir()?;
    let cfg = om_ext_memory::MemoryRuntimeConfig {
        mode: om_ext_memory::MemoryMode::SleepOnly,
        reranker: om_ext_memory::RerankerMode::Disabled,
        ..om_ext_memory::MemoryRuntimeConfig::default()
    };
    let h = MemoryE2eHarness::start_with_warm_observer(
        dir.path(),
        cfg,
        Some(Duration::from_millis(20)),
    )
    .await?;
    let fg_sender = BotSender::Agent(kernel::capability::Caller::Foreground);
    let bot = h
        .kernel
        .bots()
        .spawn(
            &fg_sender,
            proto::control::BotSpawnRequest::new("sleep_fail_bot", "SleepOnly error verifier"),
        )
        .await?;

    h.oracle.push_turn(Vec::new());
    h.kernel
        .bots()
        .talk(
            &fg_sender,
            &bot.id,
            vec![Part::text("Produce a durable fact under sleep_only.")],
            Priority::Normal,
            None,
        )
        .await?;
    let _ = h.wait_bot_idle(&bot.id, 1).await?;

    // Trigger `flush_for_dream` with a failing extraction -> must fail cleanly without leaving
    // `bot_schedules` armed for a 100% CPU busy-spin on `ObserverWorker`.
    h.oracle
        .push_extraction_response(Err("simulated 503 upstream outage".to_owned()));
    let observer = h.manager.observer().ok_or("missing observer")?;
    let flush_res = observer.flush_for_dream(false).await;
    assert!(flush_res.is_err(), "expected transient flush error");

    // Verify ObserverWorker stays responsive and performs a clean no-op under SleepOnly (no
    // spurious retry loop or busy-spin) and shuts down promptly.
    observer.flush_now().await?;
    assert_eq!(h.oracle.seen_extraction_prompts().len(), 1);
    tokio::time::timeout(Duration::from_secs(5), h.shutdown())
        .await
        .map_err(|_| "shutdown timed out — observer worker may be spinning")?;
    Ok(())
}
