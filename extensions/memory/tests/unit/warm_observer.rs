// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for the Phase 2 O-Machine Tape Formatter, anti-echo filter, structured extractor,
//! temporal date anchoring, and hard Bot ACL bank clamping.

use std::error::Error;

use om_ext_memory::{
    DEFAULT_MAX_CHUNK_CHARS, EffectiveBankAccess, EntitySummary, ExtractionTarget, MemoryKind,
    TapeRenderMode, build_extraction_request, chunk_events_for_extraction, clamp_extracted_bank,
    is_memory_capability_name, parse_extraction_response, prompt_allowed_write_banks,
    strip_recalled_memory_blocks,
};
use proto::capability::{CapabilityCall, namespace_remote_group};
use proto::event::{AssistantTurn, Event, EventKind, EventStream, Part, Source};
use proto::{BotId, SourceId};
use serde_json::json;

/// 2026-12-07T14:20:00Z (Monday) in Unix ms.
const MON_2026_12_07_14_20_MS: i64 = 1_796_653_200_000;

type TestResult = Result<(), Box<dyn Error>>;

fn user_event(id: u64, created_at: i64, source: Option<Source>, text: &str) -> Event {
    Event {
        id,
        stream: EventStream::Foreground,
        source,
        kind: EventKind::User {
            parts: vec![Part::text(text)],
        },
        interrupted: false,
        idempotency_key: None,
        reply_to: None,
        created_at,
    }
}

fn assistant_event(id: u64, created_at: i64, turn: AssistantTurn) -> Event {
    Event {
        id,
        stream: EventStream::Foreground,
        source: None,
        kind: EventKind::Assistant(turn),
        interrupted: false,
        idempotency_key: None,
        reply_to: None,
        created_at,
    }
}

fn cap_call(call_id: &str, name: impl Into<String>, args: serde_json::Value) -> CapabilityCall {
    CapabilityCall::new(call_id, name, args)
}

fn cap_result_event(id: u64, created_at: i64, call_id: &str, text: &str, is_error: bool) -> Event {
    Event {
        id,
        stream: EventStream::Foreground,
        source: None,
        kind: EventKind::CapabilityResult {
            call_id: call_id.to_owned(),
            parts: vec![Part::text(text)],
            is_error,
        },
        interrupted: false,
        idempotency_key: None,
        reply_to: None,
        created_at,
    }
}

#[test]
fn anti_echo_capability_matching_and_xml_stripping_block_self_feedback() -> TestResult {
    let ext_source = SourceId::new("ext:memory")?;
    let own_group = namespace_remote_group(&ext_source, "memory");
    assert_eq!(own_group, "ext_memory_memory");

    assert!(is_memory_capability_name(
        "ext_memory_memory__recall",
        Some(&own_group)
    ));
    assert!(is_memory_capability_name("memory__remember", None));
    assert!(is_memory_capability_name(
        "ext_memory_prod_a1b2_memory__forget",
        None
    ));
    assert!(!is_memory_capability_name("send", Some(&own_group)));
    assert!(!is_memory_capability_name("talk", Some(&own_group)));
    assert!(!is_memory_capability_name("shell__exec", Some(&own_group)));

    let stripped = strip_recalled_memory_blocks(
        "<recalled_memory bank=\"self/prefs\">secret echo</recalled_memory>\nActual user message",
    );
    assert_eq!(stripped, "Actual user message");
    assert_eq!(
        strip_recalled_memory_blocks("Hello <recalled_memory>unclosed trailing block"),
        "Hello"
    );
    Ok(())
}

fn build_anti_echo_fixture(own_group: &str, cli_source: &Source) -> (Vec<Event>, Vec<Event>) {
    let prior = vec![
        user_event(
            1,
            MON_2026_12_07_14_20_MS - 120_000,
            Some(cli_source.clone()),
            "We need to decide the storage journal mode.",
        ),
        assistant_event(
            2,
            MON_2026_12_07_14_20_MS - 60_000,
            AssistantTurn {
                calls: vec![cap_call(
                    "call_prior_mem",
                    format!("{own_group}__recall"),
                    json!({"query": "journal mode"}),
                )],
                ..AssistantTurn::default()
            },
        ),
    ];
    let events = vec![
        cap_result_event(
            3,
            MON_2026_12_07_14_20_MS - 50_000,
            "call_prior_mem",
            "PRIOR RECALLED MEMORY SHOULD NEVER APPEAR",
            false,
        ),
        user_event(
            4,
            MON_2026_12_07_14_20_MS,
            Some(cli_source.clone()),
            "<recalled_memory scope=\"self\">INJECTED ECHO</recalled_memory>\nLet's switch O-Machine SQLite to WAL mode.",
        ),
        assistant_event(
            5,
            MON_2026_12_07_14_20_MS + 60_000,
            AssistantTurn {
                calls: vec![
                    cap_call(
                        "call_mem_1",
                        format!("{own_group}__recall"),
                        json!({"query": "sqlite"}),
                    ),
                    cap_call("call_mem_2", "memory__remember", json!({"content": "echo"})),
                    cap_call(
                        "call_send",
                        "send",
                        json!({
                            "target": "cli:mac",
                            "text": "Confirmed: enabling SQLite WAL mode across O-Machine.",
                            "blobs": ["blob_wal_plan"]
                        }),
                    ),
                ],
                ..AssistantTurn::default()
            },
        ),
        cap_result_event(
            6,
            MON_2026_12_07_14_20_MS + 61_000,
            "call_mem_1",
            "RECALLED MEMORY RESULT 1",
            false,
        ),
        cap_result_event(
            7,
            MON_2026_12_07_14_20_MS + 62_000,
            "call_mem_2",
            "REMEMBER RESULT 2",
            false,
        ),
    ];
    (prior, events)
}

#[test]
fn tape_formatter_anchors_created_at_renders_send_and_strips_memory_calls() -> TestResult {
    let own_group = namespace_remote_group(&SourceId::new("ext:memory")?, "memory");
    let cli_source = Source::new(SourceId::new("cli:mac")?, "cli");
    let (prior, events) = build_anti_echo_fixture(&own_group, &cli_source);

    let chunks = chunk_events_for_extraction(
        &prior,
        &events,
        &TapeRenderMode::Foreground,
        Some(&own_group),
        DEFAULT_MAX_CHUNK_CHARS,
    );
    assert_eq!(chunks.len(), 1);
    let chunk = &chunks[0];
    assert_eq!((chunk.start_event_id, chunk.end_event_id), (3, 7));
    assert!(chunk.has_substantive_content);
    assert_eq!(
        chunk.channel_id.as_ref().map(SourceId::as_str),
        Some("cli:mac")
    );
    assert!(
        chunk
            .rendered_text
            .contains("[PRIOR CONTEXT - DO NOT RE-EXTRACT]")
    );
    assert!(chunk.rendered_text.contains("[2026-12-07 Mon 14:20]"));
    assert!(chunk.rendered_text.contains("[source: cli:mac]"));
    assert!(
        chunk
            .rendered_text
            .contains("Assistant -> [target: cli:mac]: Confirmed: enabling SQLite WAL mode")
    );
    assert!(
        chunk.rendered_text.contains("[attachment: blob_wal_plan]"),
        "expected flat blobs attachment rendering: {}",
        chunk.rendered_text
    );
    for forbidden in [
        "INJECTED ECHO",
        "PRIOR RECALLED MEMORY",
        "RECALLED MEMORY RESULT",
        "REMEMBER RESULT",
        "ext_memory_memory__recall",
        "memory__remember",
    ] {
        assert!(!chunk.rendered_text.contains(forbidden));
    }
    Ok(())
}

#[test]
fn tape_formatter_skips_trivial_acks_and_splits_large_backlogs_within_budget() -> TestResult {
    let cli_source = Source::new(SourceId::new("cli:mac")?, "cli");
    let trivial_events = vec![
        user_event(
            10,
            MON_2026_12_07_14_20_MS,
            Some(cli_source.clone()),
            "好的",
        ),
        assistant_event(
            11,
            MON_2026_12_07_14_20_MS + 1_000,
            AssistantTurn {
                parts: Vec::new(),
                reasoning: Vec::new(),
                calls: vec![CapabilityCall::new(
                    "c_mem",
                    "ext_memory_memory__recall",
                    json!({"query": "ok"}),
                )],
            },
        ),
        cap_result_event(
            12,
            MON_2026_12_07_14_20_MS + 2_000,
            "c_mem",
            "recalled stuff",
            false,
        ),
    ];

    let trivial_chunks = chunk_events_for_extraction(
        &[],
        &trivial_events,
        &TapeRenderMode::Foreground,
        Some("ext_memory_memory"),
        DEFAULT_MAX_CHUNK_CHARS,
    );
    assert_eq!(trivial_chunks.len(), 1);
    assert!(!trivial_chunks[0].has_substantive_content);
    assert_eq!(
        (
            trivial_chunks[0].start_event_id,
            trivial_chunks[0].end_event_id
        ),
        (10, 12)
    );

    let mut long_events = Vec::new();
    for i in 0..12u64 {
        let msg = format!(
            "Turn {i}: We deployed release v0.{i} to staging cluster with strict latency budgets and canary rollout verification."
        );
        long_events.push(user_event(
            100 + i,
            MON_2026_12_07_14_20_MS + i64::try_from(i).unwrap_or(0) * 60_000,
            Some(cli_source.clone()),
            &msg,
        ));
    }

    let split_chunks = chunk_events_for_extraction(
        &[],
        &long_events,
        &TapeRenderMode::Foreground,
        Some("ext_memory_memory"),
        600,
    );
    assert!(split_chunks.len() >= 3);
    assert_eq!(split_chunks[0].start_event_id, 100);
    assert_eq!(split_chunks.last().map_or_default(|c| c.end_event_id), 111);
    for (idx, chunk) in split_chunks.iter().enumerate() {
        assert!(chunk.rendered_text.chars().count() <= 600);
        assert!(chunk.has_substantive_content);
        if idx > 0 {
            assert_eq!(chunk.start_event_id, split_chunks[idx - 1].end_event_id + 1);
            assert!(
                chunk
                    .rendered_text
                    .contains("[PRIOR CONTEXT - DO NOT RE-EXTRACT]")
            );
        }
    }
    Ok(())
}

#[test]
fn bot_tape_rendering_and_structured_json_parser_handle_fences_and_causal_links() -> TestResult {
    let bot_id = BotId::new("b_social")?;
    let bot_mode = TapeRenderMode::Bot {
        bot_id: bot_id.clone(),
        name: "social_reply".to_owned(),
        role: "Handle community replies".to_owned(),
        anchor_text: Some("Always stay polite and concise.".to_owned()),
        status_note: Some("Replied to Alice".to_owned()),
    };
    let bot_events = vec![
        Event {
            id: 50,
            stream: EventStream::Bot(bot_id),
            source: None,
            kind: EventKind::Assistant(AssistantTurn {
                parts: vec![Part::text("Completed Alice's thread about O-Machine.")],
                reasoning: Vec::new(),
                calls: vec![CapabilityCall::new(
                    "talk_1",
                    "talk",
                    json!({
                        "to": "foreground",
                        "text": "Alice prefers concise technical answers."
                    }),
                )],
            }),
            interrupted: false,
            idempotency_key: None,
            reply_to: None,
            created_at: MON_2026_12_07_14_20_MS,
        },
        cap_result_event(
            51,
            MON_2026_12_07_14_20_MS + 5_000,
            "err_call",
            "rate limit hit; retried successfully after 2s",
            true,
        ),
    ];

    let chunks = chunk_events_for_extraction(&[], &bot_events, &bot_mode, None, 4_000);
    assert_eq!(chunks.len(), 1);
    assert!(chunks[0].rendered_text.contains("[BOT PROFILE]"));
    assert!(
        chunks[0]
            .rendered_text
            .contains("status_note: Replied to Alice")
    );
    assert!(
        chunks[0]
            .rendered_text
            .contains("Assistant -> [to: foreground]: Alice prefers concise technical answers.")
    );
    assert!(
        chunks[0]
            .rendered_text
            .contains("[Tool error]: rate limit hit")
    );

    let known_entities = vec![EntitySummary {
        id: "ent_1".to_owned(),
        canonical_name: "Alice".to_owned(),
        kind: "person".to_owned(),
        aliases: vec!["@alice".to_owned()],
        mention_count: 4,
    }];
    let target = proto::InferenceTarget::Slot(proto::ModelSlot::Utility);
    let existing_banks = vec!["work/o-machine".to_owned(), "peer/alice".to_owned()];
    let req = build_extraction_request(
        &chunks[0],
        &bot_mode,
        &["bot/b_social".to_owned(), "peer/alice".to_owned()],
        &existing_banks,
        &known_entities,
        &target,
    );
    assert_eq!(req.target, target);
    assert_eq!(req.max_tokens, None);
    assert_eq!(req.temperature, Some(0.1));
    let prompt_text = req.parts[0].as_text().unwrap_or_default();
    assert!(prompt_text.contains("[KNOWN ENTITIES]"));
    assert!(prompt_text.contains("Alice (person) [aliases: @alice]"));
    Ok(())
}

#[test]
fn structured_json_parser_handles_fences_dates_coercion_and_causal_links() -> TestResult {
    let raw_llm = r#"
Here is the structured output:
```json
{
  "episode_summary": "Bot replied to Alice and noted communication preference.",
  "episode_tags": ["Alice", "community", "alice"],
  "memories": [
    {
      "content": "O-Machine enabled SQLite WAL mode for concurrent reads.",
      "kind": "world",
      "bank": "work/o-machine",
      "tags": ["SQLite", "wal"],
      "entities": ["O-Machine", "SQLite"],
      "confidence": 1.4,
      "valid_from_iso": "2026-12-06",
      "causal_links": []
    },
    {
      "content": "   ",
      "kind": "experience",
      "bank": "self/private"
    },
    {
      "content": "Because WAL mode allows concurrent readers, warm extraction no longer stalls recall hooks.",
      "kind": "observation",
      "bank": "SELF/PRIVATE",
      "tags": ["performance"],
      "entities": ["O-Machine"],
      "confidence": 0.02,
      "causal_links": [0, 1, 2, 99]
    }
  ]
}
```
"#;

    let parsed = parse_extraction_response(raw_llm, MON_2026_12_07_14_20_MS)?;
    assert_eq!(parsed.episode_tags, vec!["alice", "community"]);
    assert_eq!(parsed.memories.len(), 2);
    assert_eq!(parsed.memories[0].kind, MemoryKind::World);
    assert!((parsed.memories[0].confidence - 1.0).abs() < 1e-6);
    assert_eq!(parsed.memories[0].valid_from_ms, Some(1_796_515_200_000));
    assert_eq!(parsed.memories[1].kind, MemoryKind::Experience);
    assert!((parsed.memories[1].confidence - 0.1).abs() < 1e-6);
    assert_eq!(
        parsed.memories[1].valid_from_ms,
        Some(MON_2026_12_07_14_20_MS)
    );
    assert_eq!(parsed.memories[1].causal_links, vec![0]);
    Ok(())
}

#[test]
fn structured_json_parser_tolerates_explicit_json_null_fields() -> TestResult {
    let raw_nulls = r#"{
        "episode_summary": null,
        "episode_tags": null,
        "memories": [
            {
                "content": "User deploys O-Machine via Docker Compose.",
                "kind": null,
                "bank": null,
                "tags": null,
                "entities": null,
                "confidence": null,
                "valid_from_iso": null,
                "causal_links": null
            }
        ]
    }"#;
    let parsed = parse_extraction_response(raw_nulls, MON_2026_12_07_14_20_MS)?;
    assert_eq!(parsed.episode_summary, "");
    assert_eq!(parsed.episode_tags, Vec::<String>::new());
    assert_eq!(parsed.memories.len(), 1);
    assert_eq!(
        parsed.memories[0].content,
        "User deploys O-Machine via Docker Compose."
    );
    assert_eq!(parsed.memories[0].kind, MemoryKind::Experience);
    assert_eq!(parsed.memories[0].tags, Vec::<String>::new());
    assert_eq!(parsed.memories[0].entities, Vec::<String>::new());
    assert_eq!(parsed.memories[0].causal_links, Vec::<usize>::new());

    let raw_null_memories =
        r#"{"episode_summary":"Chit-chat","episode_tags":null,"memories":null}"#;
    let empty_parsed = parse_extraction_response(raw_null_memories, MON_2026_12_07_14_20_MS)?;
    assert_eq!(empty_parsed.episode_summary, "Chit-chat");
    assert_eq!(empty_parsed.memories, Vec::new());
    Ok(())
}

#[test]
fn hard_acl_bank_clamping_isolates_foreground_internal_and_extension_bots() -> TestResult {
    let fg_access = EffectiveBankAccess {
        bot_owner: None,
        default_deny: false,
        explicit_rules: Vec::new(),
        read_patterns: vec!["*".to_owned()],
        write_patterns: vec!["*".to_owned()],
    };
    assert_eq!(
        clamp_extracted_bank("self/prefs", &ExtractionTarget::Foreground, &fg_access),
        "self/prefs"
    );
    assert_eq!(
        clamp_extracted_bank("bot/b_social", &ExtractionTarget::Foreground, &fg_access),
        "self/private"
    );
    assert_eq!(
        clamp_extracted_bank("../escape", &ExtractionTarget::Foreground, &fg_access),
        "self/private"
    );

    let internal_bot_id = BotId::new("b_coder")?;
    let internal_access = EffectiveBankAccess {
        bot_owner: None,
        default_deny: false,
        explicit_rules: Vec::new(),
        read_patterns: vec!["bot/b_coder".to_owned(), "self/prefs".to_owned()],
        write_patterns: vec!["bot/b_coder".to_owned(), "work/*".to_owned()],
    };
    assert_eq!(
        clamp_extracted_bank(
            "work/o-machine",
            &ExtractionTarget::Bot(internal_bot_id.clone()),
            &internal_access
        ),
        "work/o-machine"
    );
    assert_eq!(
        clamp_extracted_bank(
            "self/private",
            &ExtractionTarget::Bot(internal_bot_id.clone()),
            &internal_access
        ),
        "bot/b_coder"
    );
    assert_eq!(
        clamp_extracted_bank(
            "share/public",
            &ExtractionTarget::Bot(internal_bot_id),
            &internal_access
        ),
        "bot/b_coder"
    );

    let bot_id = BotId::new("b_social")?;
    let ext_access = EffectiveBankAccess {
        bot_owner: Some(SourceId::new("ext:social")?),
        default_deny: true,
        explicit_rules: Vec::new(),
        read_patterns: vec![
            "bot/b_social".to_owned(),
            "share/public".to_owned(),
            "peer/alice".to_owned(),
        ],
        write_patterns: vec!["bot/b_social".to_owned(), "peer/alice".to_owned()],
    };
    assert_eq!(
        clamp_extracted_bank(
            "self/private",
            &ExtractionTarget::Bot(bot_id.clone()),
            &ext_access
        ),
        "bot/b_social"
    );
    assert_eq!(
        clamp_extracted_bank(
            "share/public",
            &ExtractionTarget::Bot(bot_id.clone()),
            &ext_access
        ),
        "bot/b_social"
    );
    assert_eq!(
        clamp_extracted_bank(
            "peer/alice",
            &ExtractionTarget::Bot(bot_id.clone()),
            &ext_access
        ),
        "peer/alice"
    );
    assert_eq!(
        prompt_allowed_write_banks(&ExtractionTarget::Bot(bot_id), &ext_access),
        vec!["bot/b_social".to_owned(), "peer/alice".to_owned()]
    );
    Ok(())
}

#[test]
fn structured_json_parser_tolerates_duplicate_json_keys() -> TestResult {
    // Reproduces DeepSeek structured output emitting duplicate `episode_tags` / `tags` keys.
    let raw_dup = r#"{
        "episode_summary": "Deployed O-Machine memory update.",
        "episode_tags": ["draft"],
        "episode_tags": ["o-machine", "memory"],
        "memories": [
            {
                "content": "O-Machine runs on Hetzner VPS.",
                "kind": "world",
                "bank": "work/o-machine",
                "tags": ["old"],
                "tags": ["infra", "hetzner"],
                "entities": ["O-Machine"],
                "confidence": 0.9
            }
        ]
    }"#;
    let parsed = parse_extraction_response(raw_dup, MON_2026_12_07_14_20_MS)?;
    assert_eq!(parsed.episode_tags, vec!["o-machine", "memory"]);
    assert_eq!(parsed.memories.len(), 1);
    assert_eq!(parsed.memories[0].tags, vec!["infra", "hetzner"]);
    Ok(())
}

#[test]
fn build_extraction_request_grounds_existing_writable_banks() {
    let events = vec![user_event(
        1,
        MON_2026_12_07_14_20_MS,
        None,
        "We finalized the deployment architecture for O-Machine.",
    )];
    let chunks =
        chunk_events_for_extraction(&[], &events, &TapeRenderMode::Foreground, None, 4_000);
    let target = proto::InferenceTarget::Slot(proto::ModelSlot::Utility);

    let grounded = build_extraction_request(
        &chunks[0],
        &TapeRenderMode::Foreground,
        &["*".to_owned()],
        &["self/private".to_owned(), "work/o-machine".to_owned()],
        &[],
        &target,
    );
    let grounded_text = grounded.parts[0].as_text().unwrap_or_default();
    assert!(grounded_text.contains("[EXISTING WRITABLE BANKS - REUSE BEFORE CREATING NEW]"));
    assert!(grounded_text.contains("- self/private\n- work/o-machine"));

    let empty = build_extraction_request(
        &chunks[0],
        &TapeRenderMode::Foreground,
        &["*".to_owned()],
        &[],
        &[],
        &target,
    );
    let empty_text = empty.parts[0].as_text().unwrap_or_default();
    assert!(!empty_text.contains("[EXISTING WRITABLE BANKS - REUSE BEFORE CREATING NEW]"));
}
