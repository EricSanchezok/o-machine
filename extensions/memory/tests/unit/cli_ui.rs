// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::path::Path;

use host::theme::ColorMode;
use om_ext_memory::cli::ui;
use om_ext_memory::{
    BankAclRule, BankPermission, BankSummary, EdgeKind, EntitySummary, EpisodeRecord,
    MemoryAclGetResponse, MemoryAclSetResponse, MemoryBankListResponse, MemoryDetail,
    MemoryDreamReport, MemoryEdgeRecord, MemoryEntityLink, MemoryEntityListResponse,
    MemoryEpisodeListResponse, MemoryExportResponse, MemoryForgetResponse, MemoryGraphResponse,
    MemoryHit, MemoryKind, MemoryListResponse, MemoryModelDeleteResponse, MemoryModelSetResponse,
    MemoryModelsResponse, MemoryOrigin, MemoryRecord, MemoryRememberResponse, MemoryRuntimeConfig,
    MemorySearchResponse, MemoryStatusReport, MentalModelRecord, ProviderStatus, RecallExplain,
};
use proto::{AgentExposure, BotId, SourceId};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const SAMPLE_TS_MS: i64 = 1_733_529_600_000; // 2024-12-07 00:00 UTC

fn sample_memory(id: &str, bank: &str, kind: MemoryKind, content: &str) -> MemoryRecord {
    MemoryRecord {
        id: id.to_owned(),
        bank: bank.to_owned(),
        kind,
        content: content.to_owned(),
        tags: vec!["architecture".to_owned()],
        origin: MemoryOrigin::Explicit,
        source_actor: "foreground".to_owned(),
        confidence: 0.95,
        access_count: 3,
        last_accessed_ms: Some(SAMPLE_TS_MS + 3_600_000),
        valid_from_ms: Some(SAMPLE_TS_MS),
        valid_to_ms: None,
        superseded_by: None,
        ingested_at_ms: SAMPLE_TS_MS,
        episode_id: Some("ep_001".to_owned()),
        stream_key: Some("foreground".to_owned()),
        start_event_id: Some(10),
        end_event_id: Some(15),
        has_embedding: true,
    }
}

fn assert_plain_has_no_ansi(label: &str, rendered: &str) {
    assert!(
        !rendered.contains('\x1b'),
        "ColorMode::Plain output for {label} leaked ANSI escape codes:\n{rendered}"
    );
}

#[test]
fn cli_ui_formatters_bytes_utc_and_progress_meters() {
    assert_eq!(ui::format_bytes(512), "512 B");
    assert_eq!(ui::format_bytes(2_048), "2.0 KiB");
    assert_eq!(ui::format_bytes(1_572_864), "1.50 MiB");
    assert_eq!(ui::format_bytes(2_684_354_560), "2.50 GiB");

    assert_eq!(ui::format_utc_date(SAMPLE_TS_MS), "2024-12-07");
    let ts_1425 = SAMPLE_TS_MS + 14 * 3_600_000 + 25 * 60_000;
    assert_eq!(ui::format_utc_datetime(ts_1425), "2024-12-07 14:25 UTC");

    let meter_plain = ui::format_progress_meter(6, 10, 10, ColorMode::Plain);
    assert!(meter_plain.contains("60%"));
    assert_plain_has_no_ansi("format_progress_meter plain", &meter_plain);

    let bar_plain = ui::render_progress_bar(3, 4, 8, ColorMode::Plain);
    assert!(bar_plain.contains("75%"));
    assert_plain_has_no_ansi("render_progress_bar plain", &bar_plain);
}

#[test]
fn cli_ui_status_and_models_render_cards_and_quota_meter() {
    let report = MemoryStatusReport {
        backend: "sqlite".to_owned(),
        db_path: "/var/lib/omachine/memory.db".to_owned(),
        db_bytes: 24_576,
        schema_version: 1,
        active_memories: 10,
        historical_memories: 2,
        entities: 7,
        edges: 15,
        banks: 3,
        episodes: 4,
        cursors_tracked: 2,
        mental_models: 2,
        mental_models_dirty: 1,
        last_dream_ms: Some(SAMPLE_TS_MS + 7_200_000),
        embeddings_ready: 8,
        embeddings_pending: 2,
        embedder_model: "intfloat/multilingual-e5-small:int8".to_owned(),
        embedder_status: ProviderStatus::Ready,
        reranker_model: "cross-encoder/mmarco-mMiniLMv2-L12-H384-v1:int8".to_owned(),
        reranker_status: ProviderStatus::Loading,
        hf_endpoint_resolved: Some("https://hf-mirror.com".to_owned()),
        config_revision: 3,
        config: MemoryRuntimeConfig::default(),
    };
    let status_tty = ui::render_status(&report, ColorMode::Enabled, Some(120));
    assert!(status_tty.contains("24.0 KiB"));
    assert!(status_tty.contains("2024-12-07 02:00 UTC"));
    assert!(status_tty.contains("ready"));
    assert!(status_tty.contains("8/10"));

    let status_plain = ui::render_status(&report, ColorMode::Plain, Some(120));
    assert_plain_has_no_ansi("status", &status_plain);
    assert!(status_plain.contains("80%"));

    let models_resp = MemoryModelsResponse {
        models: vec![MentalModelRecord {
            slug: "self_prefs".to_owned(),
            bank_pattern: "self/prefs".to_owned(),
            exposure: AgentExposure::Both,
            query_prompt: "prefs".to_owned(),
            max_bytes: 2_048,
            compiled_md: "- Prefers double-shot espresso\n- Dark terminal theme".to_owned(),
            content_sha256: "abcdef0123456789abcdef".to_owned(),
            source_ids: vec!["mem_1".to_owned(), "mem_2".to_owned()],
            dirty: false,
            updated_at_ms: SAMPLE_TS_MS,
        }],
        total_slot_bytes: 512,
        reserved_slot_bytes: 2_048,
        max_slot_bytes: 16_384,
    };
    let models_tty = ui::render_models(&models_resp, ColorMode::Enabled, Some(120));
    assert!(models_tty.contains("ext:memory:self_prefs"));
    assert!(models_tty.contains("512 B / 16.0 KiB · 2.0 KiB reserved"));
    assert!(models_tty.contains("Prefers double-shot espresso"));

    let models_plain = ui::render_models(&models_resp, ColorMode::Plain, Some(120));
    assert_plain_has_no_ansi("models", &models_plain);
    assert!(models_plain.contains("ext:memory:self_prefs"));

    let set_resp = MemoryModelSetResponse {
        model: models_resp.models[0].clone(),
        created: true,
        reserved_slot_bytes: 14_336,
        max_slot_bytes: 16_384,
    };
    let set_plain = ui::render_model_set(&set_resp, ColorMode::Plain, Some(120));
    assert_plain_has_no_ansi("model_set", &set_plain);
    assert!(set_plain.contains("Created standing mental model 'self_prefs'"));
    assert!(set_plain.contains("14.0 KiB / 16.0 KiB"));
    assert!(set_plain.contains("fresh"));

    // Clean empty model renders consistently as "empty" across both `render_models` and `render_model_set`.
    let empty_clean = MentalModelRecord {
        compiled_md: String::new(),
        content_sha256: String::new(),
        source_ids: Vec::new(),
        dirty: false,
        updated_at_ms: 0,
        ..models_resp.models[0].clone()
    };
    let set_empty = ui::render_model_set(
        &MemoryModelSetResponse {
            model: empty_clean,
            created: false,
            reserved_slot_bytes: 2_048,
            max_slot_bytes: 16_384,
        },
        ColorMode::Plain,
        Some(120),
    );
    assert!(set_empty.contains("empty"));
    assert!(!set_empty.contains("fresh"));

    let del_resp = MemoryModelDeleteResponse {
        slug: "self_prefs".to_owned(),
        deleted: true,
        slot_deleted: true,
        reserved_slot_bytes: 12_288,
        max_slot_bytes: 16_384,
    };
    let del_plain = ui::render_model_delete(&del_resp, ColorMode::Plain, Some(120));
    assert_plain_has_no_ansi("model_delete", &del_plain);
    assert!(del_plain.contains("Deleted standing mental model 'self_prefs'"));
    assert!(del_plain.contains("12.0 KiB / 16.0 KiB"));
}

#[test]
fn cli_ui_inspect_renders_all_four_sections_without_plain_ansi() {
    let detail = MemoryDetail {
        memory: sample_memory("mem_a1", "work/o-machine", MemoryKind::World, "SQLite WAL"),
        entities: vec![EntitySummary {
            id: "ent_1".to_owned(),
            canonical_name: "SQLite".to_owned(),
            kind: "tool".to_owned(),
            aliases: vec!["sqlite3".to_owned()],
            mention_count: 5,
        }],
        edges: vec![
            MemoryEdgeRecord {
                src_id: "mem_a1".to_owned(),
                dst_id: "mem_b2".to_owned(),
                edge_kind: EdgeKind::Causal,
                weight: 0.85,
                created_at_ms: SAMPLE_TS_MS,
            },
            MemoryEdgeRecord {
                src_id: "mem_obs".to_owned(),
                dst_id: "mem_a1".to_owned(),
                edge_kind: EdgeKind::Derived,
                weight: 0.90,
                created_at_ms: SAMPLE_TS_MS,
            },
        ],
        evidence: vec![EpisodeRecord {
            id: "ep_001".to_owned(),
            stream_key: "foreground".to_owned(),
            bot_id: None,
            channel_id: None,
            start_event_id: 10,
            end_event_id: 15,
            started_at_ms: SAMPLE_TS_MS,
            ended_at_ms: SAMPLE_TS_MS + 60_000,
            summary: "Discussed SQLite WAL concurrency".to_owned(),
            tags: vec!["sqlite".to_owned()],
            status: "active".to_owned(),
        }],
    };
    let inspect_tty = ui::render_inspect(&detail, ColorMode::Enabled, Some(120));
    assert!(inspect_tty.contains("Linked Entities (1)"));
    assert!(inspect_tty.contains("Associative Edges (2)"));
    assert!(inspect_tty.contains("Tape Evidence (1)"));
    assert!(inspect_tty.contains("#10..#15"));

    let inspect_plain = ui::render_inspect(&detail, ColorMode::Plain, Some(120));
    assert_plain_has_no_ansi("inspect", &inspect_plain);
    assert!(inspect_plain.contains("mem_b2"));
    assert!(inspect_plain.contains("mem_obs"));
}

#[test]
fn cli_ui_entities_episodes_and_search_handle_empty_and_pagination() {
    let empty_ents = ui::render_entities(
        &MemoryEntityListResponse {
            entities: Vec::new(),
            has_more: false,
            total: 0,
        },
        0,
        ColorMode::Plain,
        Some(100),
    );
    assert_plain_has_no_ansi("empty entities", &empty_ents);
    assert!(empty_ents.contains("No entities found."));

    let paged_ents = ui::render_entities(
        &MemoryEntityListResponse {
            entities: vec![EntitySummary {
                id: "ent_1".to_owned(),
                canonical_name: "O-Machine".to_owned(),
                kind: "project".to_owned(),
                aliases: vec!["o-machine".to_owned(), "OM".to_owned()],
                mention_count: 9,
            }],
            has_more: true,
            total: 12,
        },
        0,
        ColorMode::Plain,
        Some(100),
    );
    assert_plain_has_no_ansi("paged entities", &paged_ents);
    assert!(paged_ents.contains("next: --offset 1"));

    let paged_eps = ui::render_episodes(
        &MemoryEpisodeListResponse {
            episodes: vec![EpisodeRecord {
                id: "ep_9".to_owned(),
                stream_key: "foreground".to_owned(),
                bot_id: None,
                channel_id: None,
                start_event_id: 1,
                end_event_id: 8,
                started_at_ms: SAMPLE_TS_MS,
                ended_at_ms: SAMPLE_TS_MS + 120_000,
                summary: "Architecture walkthrough".to_owned(),
                tags: vec!["design".to_owned()],
                status: "active".to_owned(),
            }],
            has_more: true,
            total: 5,
        },
        0,
        ColorMode::Plain,
        Some(120),
    );
    assert_plain_has_no_ansi("paged episodes", &paged_eps);
    assert!(paged_eps.contains("#1..#8"));
    assert!(paged_eps.contains("2024-12-07 00:02 UTC"));
    assert!(paged_eps.contains("next: --offset 1"));

    let mem = sample_memory("mem_1", "self/prefs", MemoryKind::World, "Prefers espresso");
    let search_hit = ui::render_search(
        &MemorySearchResponse {
            hits: vec![MemoryHit {
                memory: mem,
                score: 0.9123,
                explain: Some(RecallExplain {
                    vector_sim: Some(0.91),
                    bm25_score: Some(2.4),
                    lexical_coverage: Some(1.0),
                    graph_activation: None,
                    rrf_score: 0.032,
                    rerank_score: Some(0.88),
                    recency_modifier: 1.05,
                    final_score: 0.9123,
                    admitted: true,
                }),
            }],
            abstained: false,
            abstain_reason: None,
            candidates_evaluated: 12,
            elapsed_ms: 7,
        },
        true,
        ColorMode::Plain,
        Some(120),
    );
    assert_plain_has_no_ansi("search explain", &search_hit);
    assert!(search_hit.contains("1 hit(s)"));

    let abstained = ui::render_search(
        &MemorySearchResponse {
            hits: Vec::new(),
            abstained: true,
            abstain_reason: Some("below threshold".to_owned()),
            candidates_evaluated: 4,
            elapsed_ms: 2,
        },
        false,
        ColorMode::Plain,
        Some(100),
    );
    assert_plain_has_no_ansi("search abstained", &abstained);
    assert!(abstained.contains("Abstained"));
}

#[test]
fn cli_ui_secondary_cards_emit_zero_plain_ansi() -> TestResult {
    let mem = sample_memory("mem_1", "self/prefs", MemoryKind::World, "Prefers espresso");
    assert_plain_has_no_ansi(
        "list",
        &ui::render_list(
            &MemoryListResponse {
                memories: vec![mem.clone()],
                has_more: false,
                total: 1,
            },
            0,
            ColorMode::Plain,
            Some(120),
        ),
    );
    assert_plain_has_no_ansi(
        "add",
        &ui::render_add_result(
            &MemoryRememberResponse {
                memory: mem.clone(),
                created: true,
                edges_created: 2,
            },
            ColorMode::Plain,
            Some(100),
        ),
    );
    assert_plain_has_no_ansi(
        "forget",
        &ui::render_forget_result(
            &MemoryForgetResponse {
                memory_id: mem.id,
                bank: mem.bank,
                valid_to_ms: SAMPLE_TS_MS,
                invalidated: true,
            },
            ColorMode::Plain,
            Some(100),
        ),
    );

    verify_acl_cards_plain()?;
    let banks_out = ui::render_banks(
        &MemoryBankListResponse {
            banks: vec![BankSummary {
                bank: "self/prefs".to_owned(),
                active_count: 3,
                historical_count: 1,
                latest_ingested_ms: Some(SAMPLE_TS_MS),
            }],
        },
        ColorMode::Plain,
        Some(100),
    );
    assert_plain_has_no_ansi("banks", &banks_out);
    assert!(banks_out.contains("2024-12-07 00:00 UTC"));
    assert_plain_has_no_ansi(
        "dream",
        &ui::render_dream_report(&MemoryDreamReport::default(), ColorMode::Plain, Some(100)),
    );
    assert_plain_has_no_ansi(
        "export saved",
        &ui::render_export_saved(
            &MemoryExportResponse {
                markdown: "# Memory Export\n".to_owned(),
                active_count: 3,
                historical_count: 1,
                models_count: 2,
            },
            Path::new("/tmp/memory.md"),
            ColorMode::Plain,
            Some(100),
        ),
    );
    Ok(())
}

fn verify_acl_cards_plain() -> TestResult {
    let bot_id = BotId::new("b_test")?;
    assert_plain_has_no_ansi(
        "acl get",
        &ui::render_acl_get(
            &MemoryAclGetResponse {
                bot_id: bot_id.clone(),
                bot_owner: Some(SourceId::new("ext:social")?),
                default_deny: true,
                explicit_rules: vec![BankAclRule {
                    bot_id: bot_id.clone(),
                    bank_pattern: "share/public".to_owned(),
                    permission: BankPermission::Read,
                    source: "cli".to_owned(),
                    updated_at_ms: SAMPLE_TS_MS,
                }],
                effective_read_patterns: vec!["bot/b_test".to_owned(), "share/public".to_owned()],
                effective_write_patterns: vec!["bot/b_test".to_owned()],
            },
            ColorMode::Plain,
            Some(120),
        ),
    );
    assert_plain_has_no_ansi(
        "acl set",
        &ui::render_acl_set(
            &MemoryAclSetResponse {
                bot_id,
                explicit_rules: Vec::new(),
            },
            ColorMode::Plain,
            Some(100),
        ),
    );
    Ok(())
}

#[test]
fn cli_ui_graph_renders_tree_mermaid_and_dot_formats() {
    let m1 = sample_memory(
        "mem_1",
        "work/o-machine",
        MemoryKind::World,
        "SQLite \"WAL\" enables concurrent reads",
    );
    let m2 = sample_memory(
        "mem_2",
        "work/o-machine",
        MemoryKind::Experience,
        "Eliminated read-write stalls",
    );
    let resp = MemoryGraphResponse {
        nodes: vec![m1, m2],
        edges: vec![
            MemoryEdgeRecord {
                src_id: "mem_2".to_owned(),
                dst_id: "mem_1".to_owned(),
                edge_kind: EdgeKind::Causal,
                weight: 0.85,
                created_at_ms: SAMPLE_TS_MS,
            },
            MemoryEdgeRecord {
                src_id: "mem_2".to_owned(),
                dst_id: "mem_1".to_owned(),
                edge_kind: EdgeKind::Entity,
                weight: 0.60,
                created_at_ms: SAMPLE_TS_MS,
            },
        ],
        entities: vec![EntitySummary {
            id: "ent_om".to_owned(),
            canonical_name: "O-Machine".to_owned(),
            kind: "project".to_owned(),
            aliases: vec!["o-machine".to_owned()],
            mention_count: 4,
        }],
        memory_entities: vec![MemoryEntityLink {
            memory_id: "mem_1".to_owned(),
            entity_id: "ent_om".to_owned(),
        }],
        truncated: true,
        total_nodes: 5,
    };

    let tree_tty = ui::render_graph_tree(&resp, ColorMode::Enabled, Some(120));
    assert!(tree_tty.contains("work/o-machine"));
    assert!(tree_tty.contains("@O-Machine"));
    assert!(tree_tty.contains("Showing newest 2 of 5"));

    let tree_plain = ui::render_graph_tree(&resp, ColorMode::Plain, Some(120));
    assert_plain_has_no_ansi("graph tree", &tree_plain);
    assert!(tree_plain.contains("work/o-machine"));
    assert!(tree_plain.contains("mem_1"));
    assert!(tree_plain.contains("mem_2"));

    let empty_tree = ui::render_graph_tree(
        &MemoryGraphResponse {
            nodes: Vec::new(),
            edges: Vec::new(),
            entities: Vec::new(),
            memory_entities: Vec::new(),
            truncated: false,
            total_nodes: 0,
        },
        ColorMode::Plain,
        Some(100),
    );
    assert!(empty_tree.contains("No matching memories in graph."));

    let mermaid = ui::render_graph_mermaid(&resp);
    assert!(mermaid.starts_with("flowchart LR\n"));
    assert!(mermaid.contains("subgraph bank_0 [\"work/o-machine\"]"));
    assert!(mermaid.contains("SQLite 'WAL' enables concurrent reads"));
    assert!(mermaid.contains("mem_2 -- \"causal 0.85\" --> mem_1"));

    let dot = ui::render_graph_dot(&resp);
    assert!(dot.starts_with("digraph memory_graph {\n"));
    assert!(dot.contains("subgraph cluster_0 {"));
    assert!(dot.contains("SQLite \\\"WAL\\\" enables concurrent reads"));
    assert!(dot.contains("\"mem_2\" -> \"mem_1\" [label=\"causal (0.85)\"];"));
}

#[test]
fn cli_models_args_parses_subcommands_and_value_enum_exposure() -> TestResult {
    use clap::Parser as _;
    use om_ext_memory::cli::{MemoryCli, MemoryCommand, ModelExposureArg, ModelsCommand};

    let list_default = MemoryCli::try_parse_from(["om-memory", "models"])?;
    assert!(matches!(
        list_default.command,
        MemoryCommand::Models(args) if args.action.is_none()
    ));

    let list_explicit = MemoryCli::try_parse_from(["om-memory", "models", "list"])?;
    assert!(matches!(
        list_explicit.command,
        MemoryCommand::Models(args) if matches!(args.action, Some(ModelsCommand::List))
    ));

    let set_cmd = MemoryCli::try_parse_from([
        "om-memory",
        "models",
        "set",
        "work_core",
        "--bank",
        "work/*",
        "--exposure",
        "both",
        "--max-bytes",
        "1024",
        "--prompt",
        "Summarize work",
    ])?;
    match set_cmd.command {
        MemoryCommand::Models(args) => match args.action {
            Some(ModelsCommand::Set(set)) => {
                assert_eq!(set.slug, "work_core");
                assert_eq!(set.bank.as_deref(), Some("work/*"));
                assert_eq!(set.exposure, Some(ModelExposureArg::Both));
                assert_eq!(set.max_bytes, Some(1024));
                assert_eq!(set.prompt.as_deref(), Some("Summarize work"));
            }
            other => return Err(format!("expected ModelsCommand::Set, got {other:?}").into()),
        },
        other => return Err(format!("expected MemoryCommand::Models, got {other:?}").into()),
    }

    let delete_cmd = MemoryCli::try_parse_from(["om-memory", "models", "delete", "work_core"])?;
    assert!(matches!(
        delete_cmd.command,
        MemoryCommand::Models(args)
            if matches!(args.action, Some(ModelsCommand::Delete { ref slug }) if slug == "work_core")
    ));

    assert!(
        MemoryCli::try_parse_from([
            "om-memory",
            "models",
            "set",
            "work_core",
            "--exposure",
            "invalid",
        ])
        .is_err(),
        "ValueEnum --exposure must reject invalid values at parse time"
    );
    Ok(())
}
