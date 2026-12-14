// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

#[cfg(feature = "client")]
mod client_ui_tests {
    use std::collections::BTreeMap;

    use clap::{CommandFactory as _, Parser as _};
    use host::theme::ColorMode;
    use om_ext_embodied::cli::{
        BodyCommand, CerebellumCommand, CliProtocol, CliReasoningEffort, EmbodiedCli,
        EmbodiedCommand, SessionCommand, ui,
    };
    use om_ext_embodied::{
        ActionMode, BodyListResponse, BodySenseRpcResponse, BodySpec, BodySummary,
        BodyTokenCreateResponse, BodyTransportSpec, CerebellumCatalogPresetModel,
        CerebellumCatalogProtocol, CerebellumCatalogResponse, CerebellumDiscoverModelsResponse,
        CerebellumListResponse, CerebellumProtocol, CerebellumProtocolCategory,
        CerebellumTestReport, DiscoveredCerebellumModel, EmbodiedConfigTestReport,
        EmbodiedSenseFrame, EmbodiedStatusReport, HysteresisDecisionKind, SessionListResponse,
        SessionSnapshot, SessionState, SessionTraceEntry, SessionTraceResponse,
    };
    use proto::control::{DoctorCheck, DoctorStatus};
    use proto::{BlobId, ReasoningEffort};
    use serde_json::json;

    #[test]
    fn clap_cli_command_tree_has_no_flag_conflicts() {
        EmbodiedCli::command().debug_assert();
    }

    #[test]
    fn cli_cerebellum_add_parses_canonical_reasoning_effort()
    -> Result<(), Box<dyn std::error::Error>> {
        for (raw, expected) in [
            ("off", ReasoningEffort::Off),
            ("low", ReasoningEffort::Low),
            ("medium", ReasoningEffort::Medium),
            ("high", ReasoningEffort::High),
            ("max", ReasoningEffort::Max),
        ] {
            let parsed = EmbodiedCli::try_parse_from([
                "om-embodied",
                "cerebellum",
                "add",
                "fast_llm",
                "--protocol",
                "openai-chat",
                "--url",
                "http://127.0.0.1:8000",
                "--model",
                "deepseek-chat",
                "--reasoning-effort",
                raw,
            ])?;
            match parsed.command {
                EmbodiedCommand::Cerebellum {
                    action: CerebellumCommand::Add(args),
                } => {
                    let mapped: Option<ReasoningEffort> = args.reasoning_effort.map(Into::into);
                    assert_eq!(mapped, Some(expected));
                    let _ = CliReasoningEffort::Off;
                }
                other => return Err(format!("unexpected parsed command: {other:?}").into()),
            }
        }

        assert!(
            EmbodiedCli::try_parse_from([
                "om-embodied",
                "cerebellum",
                "add",
                "fast_llm",
                "--protocol",
                "openai-chat",
                "--url",
                "http://127.0.0.1:8000",
                "--model",
                "deepseek-chat",
                "--reasoning-effort",
                "invalid",
            ])
            .is_err()
        );
        Ok(())
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn cli_parses_namespace_doctor_events_watch_sense_patch_and_trace_follow()
    -> Result<(), Box<dyn std::error::Error>> {
        let doc =
            EmbodiedCli::try_parse_from(["om-embodied", "--namespace", "embodied-lab", "doctor"])?;
        assert_eq!(doc.namespace.as_deref(), Some("embodied-lab"));
        assert!(matches!(doc.command, EmbodiedCommand::Doctor));

        let mut injected = EmbodiedCli::try_parse_from(["om-embodied", "status"])?;
        assert_eq!(injected.namespace, None);
        injected.target.extension_id = Some("embodied-lab".to_owned());
        assert_eq!(
            injected.target.resolve_control_namespace(
                injected.namespace.as_deref(),
                om_ext_embodied::EMBODIED_CONTROL_NAMESPACE,
            ),
            "embodied-lab"
        );
        assert!(
            EmbodiedCli::try_parse_from([
                "om-embodied",
                "body",
                "sense",
                "arm_1",
                "--out",
                "/tmp/frames",
            ])
            .is_err(),
            "body sense --out must require --media"
        );

        let ev = EmbodiedCli::try_parse_from([
            "om-embodied",
            "events",
            "--body",
            "arm_1",
            "--limit",
            "5",
        ])?;
        match ev.command {
            EmbodiedCommand::Events(args) => {
                assert_eq!(args.body.as_deref(), Some("arm_1"));
                assert_eq!(args.limit, Some(5));
            }
            other => return Err(format!("unexpected events parse: {other:?}").into()),
        }

        let watch = EmbodiedCli::try_parse_from([
            "om-embodied",
            "watch",
            "--body",
            "arm_1",
            "--interval-secs",
            "2",
        ])?;
        match watch.command {
            EmbodiedCommand::Watch(args) => {
                assert_eq!(args.body.as_deref(), Some("arm_1"));
                assert_eq!(args.interval_secs, 2);
            }
            other => return Err(format!("unexpected watch parse: {other:?}").into()),
        }

        let sense = EmbodiedCli::try_parse_from([
            "om-embodied",
            "body",
            "sense",
            "arm_1",
            "--media",
            "--stream",
            "primary_rgb",
            "--out",
            "/tmp/frames",
        ])?;
        match sense.command {
            EmbodiedCommand::Body {
                action: BodyCommand::Sense(args),
            } => {
                assert_eq!(args.body_id, "arm_1");
                assert!(args.media);
                assert_eq!(args.streams, vec!["primary_rgb".to_owned()]);
                assert!(args.out.is_some());
            }
            other => return Err(format!("unexpected body sense parse: {other:?}").into()),
        }

        let bpatch = EmbodiedCli::try_parse_from([
            "om-embodied",
            "body",
            "patch",
            "arm_1",
            "--clear-name",
            "--max-rate-hz",
            "15",
        ])?;
        match bpatch.command {
            EmbodiedCommand::Body {
                action: BodyCommand::Patch(args),
            } => {
                assert_eq!(args.body_id, "arm_1");
                assert!(args.clear_name);
                assert_eq!(args.max_rate_hz, Some(15));
            }
            other => return Err(format!("unexpected body patch parse: {other:?}").into()),
        }

        let cpatch = EmbodiedCli::try_parse_from([
            "om-embodied",
            "cerebellum",
            "patch",
            "s1",
            "--protocol",
            "openrouter-decisions",
            "--model",
            "liquid/d1.3-ultra",
            "--extra",
            "temperature=0.2",
            "--clear-extra",
            "legacy_flag",
            "--clear-fallback",
            "--clear-default-for-mode",
            "discrete-choice",
        ])?;
        match cpatch.command {
            EmbodiedCommand::Cerebellum {
                action: CerebellumCommand::Patch(args),
            } => {
                assert_eq!(args.id, "s1");
                assert_eq!(args.protocol, Some(CliProtocol::OpenrouterDecisions));
                assert_eq!(args.model.as_deref(), Some("liquid/d1.3-ultra"));
                assert_eq!(args.extra, vec!["temperature=0.2".to_owned()]);
                assert_eq!(args.clear_extra, vec!["legacy_flag".to_owned()]);
                assert!(args.clear_fallback);
                assert!(args.clear_default_for_mode.is_some());
            }
            other => return Err(format!("unexpected cerebellum patch parse: {other:?}").into()),
        }

        let catalog_cmd = EmbodiedCli::try_parse_from(["om-embodied", "cerebellum", "catalog"])?;
        assert!(matches!(
            catalog_cmd.command,
            EmbodiedCommand::Cerebellum {
                action: CerebellumCommand::Catalog
            }
        ));

        let models_cmd = EmbodiedCli::try_parse_from([
            "om-embodied",
            "cerebellum",
            "models",
            "--query",
            "liquid",
            "--vision",
            "--free",
            "--refresh",
        ])?;
        match models_cmd.command {
            EmbodiedCommand::Cerebellum {
                action: CerebellumCommand::Models(args),
            } => {
                assert_eq!(args.protocol, CliProtocol::OpenrouterDecisions);
                assert_eq!(args.query.as_deref(), Some("liquid"));
                assert!(args.vision);
                assert!(args.free);
                assert!(args.refresh);
            }
            other => return Err(format!("unexpected cerebellum models parse: {other:?}").into()),
        }

        let add_default_ep = EmbodiedCli::try_parse_from([
            "om-embodied",
            "cerebellum",
            "add",
            "or_main",
            "--protocol",
            "openrouter-decisions",
            "--model",
            "liquid/d1.3-ultra",
        ])?;
        match add_default_ep.command {
            EmbodiedCommand::Cerebellum {
                action: CerebellumCommand::Add(args),
            } => {
                assert_eq!(args.protocol, CliProtocol::OpenrouterDecisions);
                assert_eq!(args.url, None);
                assert_eq!(args.model.as_deref(), Some("liquid/d1.3-ultra"));
            }
            other => return Err(format!("unexpected cerebellum add parse: {other:?}").into()),
        }

        let draft_test = EmbodiedCli::try_parse_from([
            "om-embodied",
            "cerebellum",
            "test",
            "--draft",
            "--protocol",
            "gemini-decisions",
            "--reuse-secret-from",
            "gem_saved",
        ])?;
        match draft_test.command {
            EmbodiedCommand::Cerebellum {
                action: CerebellumCommand::Test(args),
            } => {
                assert!(args.draft);
                assert_eq!(args.id, None);
                assert_eq!(args.protocol, Some(CliProtocol::GeminiDecisions));
                assert_eq!(args.reuse_secret_from.as_deref(), Some("gem_saved"));
            }
            other => return Err(format!("unexpected cerebellum draft test: {other:?}").into()),
        }

        let trace = EmbodiedCli::try_parse_from([
            "om-embodied",
            "session",
            "trace",
            "arm_1",
            "--after",
            "42",
            "--follow",
        ])?;
        match trace.command {
            EmbodiedCommand::Session {
                action: SessionCommand::Trace(args),
            } => {
                assert_eq!(args.body_id, "arm_1");
                assert_eq!(args.after, Some(42));
                assert!(args.follow);
            }
            other => return Err(format!("unexpected session trace parse: {other:?}").into()),
        }
        Ok(())
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn cli_ui_renderers_produce_clean_tables_without_panicking() {
        let status = EmbodiedStatusReport {
            source_id: "ext:embodied".to_owned(),
            control_namespace: Some("embodied".to_owned()),
            config_revision: 3,
            ws_listen_addr: Some("127.0.0.1:9470".to_owned()),
            base_group: "body".to_owned(),
            cerebellum_count: 2,
            body_count: 1,
            online_body_count: 1,
            active_session_count: 1,
            dynamic_group_count: 1,
            mode_defaults: BTreeMap::from([(ActionMode::DiscreteChoice, "djev_a".to_owned())]),
            disconnect_grace_secs: 300,
            default_max_rate_hz: 10,
            force_require_safety_unlock: false,
        };
        let rendered = ui::render_status(&status, ColorMode::Plain);
        assert!(rendered.contains("127.0.0.1:9470"));
        assert!(rendered.contains("djev_a"));
        assert!(rendered.contains("embodied"));

        let doctor = ui::render_doctor(
            &EmbodiedConfigTestReport {
                ok: true,
                ws_listen_addr: Some("127.0.0.1:9470".to_owned()),
                message: "all good".to_owned(),
                checks: vec![DoctorCheck {
                    name: "runtime_config".to_owned(),
                    status: DoctorStatus::Pass,
                    summary: "valid".to_owned(),
                    details: None,
                }],
            },
            ColorMode::Plain,
        );
        assert!(doctor.contains("PASS"));
        assert!(doctor.contains("runtime_config"));

        let sense = ui::render_body_sense(
            &BodySenseRpcResponse {
                body_id: "b1".to_owned(),
                sequence: 42,
                timestamp_ms: 1_796_738_000_000,
                summary_text: "arm idle at home pose".to_owned(),
                state: json!({ "gripper": "open" }),
                tensors: Vec::new(),
                frames: vec![EmbodiedSenseFrame {
                    stream_id: "primary_rgb".to_owned(),
                    frame_id: "frm_1".to_owned(),
                    blob_id: BlobId::new(format!("sha256:{}", "a".repeat(64)))
                        .unwrap_or_else(|_| unreachable!()),
                    mime: "image/jpeg".to_owned(),
                    width: Some(640),
                    height: Some(480),
                    size_bytes: 1234,
                    timestamp_ms: 1_796_738_000_000,
                }],
                missing_frames: Vec::new(),
                cues: Vec::new(),
                active_execution: None,
                options: Vec::new(),
            },
            &[("frm_1".to_owned(), "/tmp/primary_rgb_frm_1.jpg".to_owned())],
            ColorMode::Plain,
        );
        assert!(sense.contains("primary_rgb"));
        assert!(sense.contains("640x480"));
        assert!(sense.contains("/tmp/primary_rgb_frm_1.jpg"));

        let sig_line = ui::render_signal_event_line(
            1_796_738_000_000,
            "embodied.session.changed",
            &json!({
                "body_id": "b1",
                "change": "attached",
                "state": "ready_idle",
                "directive_revision": 1
            }),
            ColorMode::Plain,
        );
        assert!(sig_line.contains("embodied.session.changed"));
        assert!(sig_line.contains("change=attached"));

        assert!(
            ui::render_cerebellum_list(
                &CerebellumListResponse {
                    cerebellums: Vec::new(),
                    mode_defaults: BTreeMap::new(),
                },
                ColorMode::Plain,
            )
            .contains("No remote Cerebellums")
        );

        let probe = ui::render_cerebellum_test(
            &CerebellumTestReport {
                cerebellum_id: Some("c1".to_owned()),
                protocol: CerebellumProtocol::TypeSafeSystemOne,
                resolved_endpoint: "https://api.typesafe.ai/v1/systemone".to_owned(),
                resolved_model: Some("jev-latest".to_owned()),
                ok: true,
                latency_ms: 42,
                message: "ok".to_owned(),
            },
            ColorMode::Plain,
        );
        assert!(probe.contains("PASS"));
        assert!(probe.contains("42ms"));
        assert!(probe.contains("jev-latest"));

        let draft_probe = ui::render_cerebellum_test(
            &CerebellumTestReport {
                cerebellum_id: None,
                protocol: CerebellumProtocol::OpenRouterDecisions,
                resolved_endpoint: "https://openrouter.ai/api/alpha/decisions".to_owned(),
                resolved_model: Some("liquid/d1.3-ultra".to_owned()),
                ok: true,
                latency_ms: 55,
                message: "ok".to_owned(),
            },
            ColorMode::Plain,
        );
        assert!(draft_probe.contains("<draft>"));
        assert!(draft_probe.contains("liquid/d1.3-ultra"));

        let catalog_out = ui::render_cerebellum_catalog(
            &CerebellumCatalogResponse {
                protocols: vec![CerebellumCatalogProtocol {
                    protocol: CerebellumProtocol::OpenRouterDecisions,
                    display_name: "OpenRouter Decisions".to_owned(),
                    category: CerebellumProtocolCategory::Decision,
                    description: "Multi-model gateway".to_owned(),
                    default_endpoint: Some("https://openrouter.ai/api/alpha/decisions".to_owned()),
                    default_model: None,
                    default_auth_header: None,
                    default_env_vars: vec!["OPENROUTER_API_KEY".to_owned()],
                    default_action_modes: vec![ActionMode::DiscreteChoice],
                    requires_endpoint: false,
                    requires_model: true,
                    supports_vision_by_default: true,
                    supports_live_model_discovery: true,
                    recommended_models: vec![CerebellumCatalogPresetModel {
                        id: "liquid/d1.3-ultra".to_owned(),
                        name: "Liquid D1.3 Ultra".to_owned(),
                        supports_vision: true,
                        context_length: Some(128_000),
                        prompt_price_per_million_usd: Some(0.042),
                        summary: "Fast multimodal decision model".to_owned(),
                    }],
                }],
            },
            ColorMode::Plain,
        );
        assert!(catalog_out.contains("openrouter_decisions"));
        assert!(catalog_out.contains("liquid/d1.3-ultra"));

        let models_out = ui::render_discovered_models(
            &CerebellumDiscoverModelsResponse {
                protocol: CerebellumProtocol::OpenRouterDecisions,
                source_url: "https://openrouter.ai/api/v1/models?output_modalities=decisions"
                    .to_owned(),
                cached: false,
                fetched_at_ms: 1_796_738_000_000,
                models: vec![DiscoveredCerebellumModel {
                    id: "liquid/d1.3-ultra".to_owned(),
                    name: "Liquid D1.3 Ultra".to_owned(),
                    context_length: 128_000,
                    input_modalities: vec!["text".to_owned(), "image".to_owned()],
                    supports_vision: true,
                    prompt_price_per_million_usd: 0.042,
                    is_free: false,
                    created_at_secs: Some(1_796_700_000),
                }],
            },
            ColorMode::Plain,
        );
        assert!(models_out.contains("liquid/d1.3-ultra"));
        assert!(models_out.contains("128k"));
        assert!(models_out.contains("$0.042/M"));

        assert!(
            ui::render_body_list(&BodyListResponse { bodies: Vec::new() }, ColorMode::Plain)
                .contains("No Bodies")
        );

        let tok = ui::render_body_token(
            &BodyTokenCreateResponse {
                body_id: "b1".to_owned(),
                bearer_token: "om-bt-test".to_owned(),
                ws_url: Some("ws://127.0.0.1:9470/v1/body".to_owned()),
            },
            ColorMode::Plain,
        );
        assert!(tok.contains("om-bt-test"));

        let snap = SessionSnapshot {
            body_id: "b1".to_owned(),
            display_name: "Body 1".to_owned(),
            kind_label: None,
            online: true,
            state: SessionState::ReadyIdle,
            bound_bot_id: None,
            disconnect_policy: om_ext_embodied::DisconnectPolicy::Stop,
            require_safety_unlock: false,
            safety_locked: false,
            operator_safety_locked: false,
            body_safety_locked: false,
            active_cerebellum_id: Some("c1".to_owned()),
            directive_revision: 3,
            directive: None,
            dynamic_group_name: None,
            namespaced_group_name: None,
            last_perception_sequence: 10,
            last_perception_at_ms: None,
            last_summary_preview: Some("idle".to_owned()),
            total_steps: 5,
            steady_state_continued_ticks: 0,
            stale_dropped_steps: 1,
            total_escalations: 0,
            hold_reason: None,
        };
        let sess_list = ui::render_session_list(
            &SessionListResponse {
                sessions: vec![snap.clone()],
            },
            ColorMode::Plain,
        );
        assert!(sess_list.contains("b1"));
        assert!(ui::render_session_detail(&snap, ColorMode::Plain).contains("ready_idle"));

        let trace = ui::render_session_trace(
            &SessionTraceResponse {
                body_id: "b1".to_owned(),
                entries: vec![SessionTraceEntry {
                    usage: None,
                    axis_choices: std::collections::BTreeMap::new(),
                    frame_age_ms: None,
                    timestamp_ms: 1_796_738_000_000,
                    body_id: "b1".to_owned(),
                    directive_revision: 3,
                    step_sequence: 1,
                    perception_sequence: 10,
                    cerebellum_id: "c1".to_owned(),
                    latency_ms: 35,
                    option_count: 2,
                    selected_option_id: Some("opt_1".to_owned()),
                    top1_probability: Some(0.92),
                    normalized_entropy: Some(0.11),
                    disposition: HysteresisDecisionKind::HeldByCommitWindow,
                    execute_status: None,
                    execute_sequence: Some(1),
                    escalation_code: None,
                    note: Some("commit window active".to_owned()),
                }],
                latest_step_sequence: 1,
                has_more: false,
            },
            ColorMode::Plain,
        );
        assert!(trace.contains("opt_1"));
        assert!(trace.contains("0.92"));
        assert!(trace.contains("held_by_commit_window"));
        assert!(trace.contains("commit window active"));

        let watch = ui::render_watch_snapshot(
            &status,
            &SessionListResponse {
                sessions: vec![snap],
            },
            &[sig_line],
            ColorMode::Plain,
        );
        assert!(watch.contains("Embodied Watch"));
        assert!(watch.contains("Recent Signals"));

        // Regression: `next_trace_follow_cursor` must advance by the last returned entry when
        // `has_more == true` instead of jumping to `latest_step_sequence` and skipping pages.
        let paged = SessionTraceResponse {
            body_id: "b1".to_owned(),
            entries: vec![SessionTraceEntry {
                usage: None,
                axis_choices: std::collections::BTreeMap::new(),
                frame_age_ms: None,
                timestamp_ms: 1_796_738_000_000,
                body_id: "b1".to_owned(),
                directive_revision: 1,
                step_sequence: 10,
                perception_sequence: 10,
                cerebellum_id: "c1".to_owned(),
                latency_ms: 20,
                option_count: 2,
                selected_option_id: None,
                top1_probability: None,
                normalized_entropy: None,
                disposition: HysteresisDecisionKind::HeldByCommitWindow,
                execute_status: None,
                execute_sequence: Some(10),
                escalation_code: None,
                note: None,
            }],
            latest_step_sequence: 100,
            has_more: true,
        };
        assert_eq!(
            om_ext_embodied::cli::next_trace_follow_cursor(Some(0), &paged),
            Some(10)
        );
        let empty_initial = SessionTraceResponse {
            body_id: "b1".to_owned(),
            entries: Vec::new(),
            latest_step_sequence: 42,
            has_more: false,
        };
        assert_eq!(
            om_ext_embodied::cli::next_trace_follow_cursor(None, &empty_initial),
            Some(42)
        );
        assert_eq!(
            om_ext_embodied::cli::next_trace_follow_cursor(Some(10), &empty_initial),
            Some(10)
        );
    }

    #[test]
    fn cli_body_add_infers_transport_and_merges_trailing_args()
    -> Result<(), Box<dyn std::error::Error>> {
        let stdio_add = EmbodiedCli::try_parse_from([
            "om-embodied",
            "body",
            "add",
            "minecraft",
            "--cerebellum",
            "typesafe_jev",
            "--command",
            "npx",
            "--arg",
            "--yes",
            "--cwd",
            "/tmp/mc",
            "--env",
            "NODE_ENV=production",
            "--env",
            "EXTRA=a=b",
            "--",
            "@omachine/body-minecraft",
            "--transport",
            "stdio",
            "--viewer-port",
            "3007",
        ])?;
        match stdio_add.command {
            EmbodiedCommand::Body {
                action: BodyCommand::Add(args),
            } => {
                assert_eq!(
                    args.resolve_transport()?,
                    BodyTransportSpec::Stdio {
                        command: "npx".to_owned(),
                        args: vec![
                            "--yes".to_owned(),
                            "@omachine/body-minecraft".to_owned(),
                            "--transport".to_owned(),
                            "stdio".to_owned(),
                            "--viewer-port".to_owned(),
                            "3007".to_owned(),
                        ],
                        cwd: Some("/tmp/mc".to_owned()),
                        env: BTreeMap::from([
                            ("EXTRA".to_owned(), "a=b".to_owned()),
                            ("NODE_ENV".to_owned(), "production".to_owned()),
                        ]),
                    }
                );
            }
            other => return Err(format!("unexpected body add parse: {other:?}").into()),
        }

        let fwd_add = EmbodiedCli::try_parse_from([
            "om-embodied",
            "body",
            "add",
            "lan_arm",
            "--url",
            "ws://192.168.1.50:9000/v1/body",
        ])?;
        match fwd_add.command {
            EmbodiedCommand::Body {
                action: BodyCommand::Add(args),
            } => {
                assert_eq!(
                    args.resolve_transport()?,
                    BodyTransportSpec::ForwardWs {
                        url: "ws://192.168.1.50:9000/v1/body".to_owned(),
                    }
                );
            }
            other => return Err(format!("unexpected forward-ws add parse: {other:?}").into()),
        }

        let rev_add = EmbodiedCli::try_parse_from(["om-embodied", "body", "add", "edge_bot"])?;
        match rev_add.command {
            EmbodiedCommand::Body {
                action: BodyCommand::Add(args),
            } => {
                assert_eq!(args.resolve_transport()?, BodyTransportSpec::ReverseWs);
            }
            other => return Err(format!("unexpected reverse-ws add parse: {other:?}").into()),
        }
        Ok(())
    }

    #[test]
    fn cli_body_patch_infers_stdio_and_rejects_conflicting_transport_flags()
    -> Result<(), Box<dyn std::error::Error>> {
        let bad_reverse = EmbodiedCli::try_parse_from([
            "om-embodied",
            "body",
            "add",
            "bad_rev",
            "--transport",
            "reverse-ws",
            "--command",
            "npx",
        ])?;
        match bad_reverse.command {
            EmbodiedCommand::Body {
                action: BodyCommand::Add(args),
            } => assert!(args.resolve_transport().is_err()),
            other => return Err(format!("unexpected parse: {other:?}").into()),
        }

        let bad_env = EmbodiedCli::try_parse_from([
            "om-embodied",
            "body",
            "add",
            "bad_env",
            "--command",
            "node",
            "--env",
            "MISSING_EQUALS",
        ])?;
        match bad_env.command {
            EmbodiedCommand::Body {
                action: BodyCommand::Add(args),
            } => assert!(args.resolve_transport().is_err()),
            other => return Err(format!("unexpected parse: {other:?}").into()),
        }

        let stdio_patch = EmbodiedCli::try_parse_from([
            "om-embodied",
            "body",
            "patch",
            "minecraft",
            "--command",
            "node",
            "--",
            "dist/main.js",
            "--transport",
            "stdio",
        ])?;
        match stdio_patch.command {
            EmbodiedCommand::Body {
                action: BodyCommand::Patch(args),
            } => {
                assert_eq!(
                    args.resolve_transport()?,
                    Some(BodyTransportSpec::Stdio {
                        command: "node".to_owned(),
                        args: vec![
                            "dist/main.js".to_owned(),
                            "--transport".to_owned(),
                            "stdio".to_owned(),
                        ],
                        cwd: None,
                        env: BTreeMap::new(),
                    })
                );
            }
            other => return Err(format!("unexpected body patch parse: {other:?}").into()),
        }

        let orphan_patch = EmbodiedCli::try_parse_from([
            "om-embodied",
            "body",
            "patch",
            "minecraft",
            "--env",
            "FOO=bar",
        ])?;
        match orphan_patch.command {
            EmbodiedCommand::Body {
                action: BodyCommand::Patch(args),
            } => assert!(args.resolve_transport().is_err()),
            other => return Err(format!("unexpected orphan patch parse: {other:?}").into()),
        }
        Ok(())
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn cli_body_enable_disable_secret_env_file_and_redaction()
    -> Result<(), Box<dyn std::error::Error>> {
        let enable_cmd =
            EmbodiedCli::try_parse_from(["om-embodied", "body", "enable", "minecraft"])?;
        assert!(matches!(
            enable_cmd.command,
            EmbodiedCommand::Body {
                action: BodyCommand::Enable { ref body_id }
            } if body_id == "minecraft"
        ));

        let disable_cmd =
            EmbodiedCli::try_parse_from(["om-embodied", "body", "disable", "minecraft"])?;
        assert!(matches!(
            disable_cmd.command,
            EmbodiedCommand::Body {
                action: BodyCommand::Disable { ref body_id }
            } if body_id == "minecraft"
        ));

        let secret_add = EmbodiedCli::try_parse_from([
            "om-embodied",
            "body",
            "add",
            "minecraft",
            "--disabled",
            "--command",
            "npx",
            "--secret-env",
            "MY_SECRET=super-secret-value-xyz",
            "--",
            "-y",
            "@omachine/body-minecraft",
        ])?;
        match secret_add.command {
            EmbodiedCommand::Body {
                action: BodyCommand::Add(args),
            } => {
                assert!(args.disabled);
                let dbg = format!("{args:?}");
                assert!(!dbg.contains("super-secret-value-xyz"));
                let _ = args.resolve_transport()?;
                let secrets = args.resolve_secret_env()?.ok_or("missing secret_env")?;
                assert_eq!(
                    secrets.get("MY_SECRET").map(String::as_str),
                    Some("super-secret-value-xyz")
                );
            }
            other => return Err(format!("unexpected add parse: {other:?}").into()),
        }

        // Regression (B3): malformed `--secret-env` without `=` must NOT echo raw input in error.
        let malformed_secret = EmbodiedCli::try_parse_from([
            "om-embodied",
            "body",
            "add",
            "minecraft",
            "--command",
            "npx",
            "--secret-env",
            "sk-raw-secret-without-equals-999",
        ])?;
        match malformed_secret.command {
            EmbodiedCommand::Body {
                action: BodyCommand::Add(args),
            } => {
                let err = args
                    .resolve_secret_env()
                    .err()
                    .ok_or("expected malformed secret-env error")?;
                assert!(
                    !err.to_string().contains("sk-raw-secret-without-equals-999"),
                    "error leaked raw secret: {err}"
                );
            }
            other => return Err(format!("unexpected malformed parse: {other:?}").into()),
        }

        // Bounded `--secret-env-file` loading: valid (trims trailing newline), empty, oversized.
        let tmp = tempfile::tempdir()?;
        let valid_file = tmp.path().join("tok.txt");
        std::fs::write(&valid_file, "file-secret-value-777\r\n")?;
        let empty_file = tmp.path().join("empty.txt");
        std::fs::write(&empty_file, "\n")?;
        let huge_file = tmp.path().join("huge.txt");
        std::fs::write(&huge_file, vec![b'A'; 65 * 1024])?;

        let file_add = EmbodiedCli::try_parse_from([
            "om-embodied",
            "body",
            "add",
            "minecraft",
            "--command",
            "npx",
            "--secret-env-file",
            &format!("FILE_KEY={}", valid_file.display()),
        ])?;
        match file_add.command {
            EmbodiedCommand::Body {
                action: BodyCommand::Add(args),
            } => {
                let secrets = args.resolve_secret_env()?.ok_or("missing file secret")?;
                assert_eq!(
                    secrets.get("FILE_KEY").map(String::as_str),
                    Some("file-secret-value-777")
                );
            }
            other => return Err(format!("unexpected file add parse: {other:?}").into()),
        }

        for bad_path in [&empty_file, &huge_file] {
            let bad_file_add = EmbodiedCli::try_parse_from([
                "om-embodied",
                "body",
                "add",
                "minecraft",
                "--command",
                "npx",
                "--secret-env-file",
                &format!("FILE_KEY={}", bad_path.display()),
            ])?;
            match bad_file_add.command {
                EmbodiedCommand::Body {
                    action: BodyCommand::Add(args),
                } => assert!(args.resolve_secret_env().is_err()),
                other => return Err(format!("unexpected bad file add parse: {other:?}").into()),
            }
        }

        // Non-stdio body add with --secret-env must fail cleanly.
        let bad_secret_add = EmbodiedCli::try_parse_from([
            "om-embodied",
            "body",
            "add",
            "edge_bot",
            "--secret-env",
            "MY_SECRET=val",
        ])?;
        match bad_secret_add.command {
            EmbodiedCommand::Body {
                action: BodyCommand::Add(args),
            } => assert!(args.resolve_transport().is_err()),
            other => return Err(format!("unexpected bad add parse: {other:?}").into()),
        }

        // Body patch allows rotating secret_env & toggling enabled without re-specifying --command,
        // and rejects setting & unsetting the exact same key.
        let secret_patch = EmbodiedCli::try_parse_from([
            "om-embodied",
            "body",
            "patch",
            "minecraft",
            "--enabled",
            "false",
            "--secret-env",
            "ROTATED_KEY=new-secret-abc",
            "--unset-secret-env",
            "OLD_KEY",
        ])?;
        match secret_patch.command {
            EmbodiedCommand::Body {
                action: BodyCommand::Patch(args),
            } => {
                assert_eq!(args.enabled, Some(false));
                assert_eq!(args.unset_secret_env, vec!["OLD_KEY".to_owned()]);
                assert!(args.resolve_transport()?.is_none());
                let dbg = format!("{args:?}");
                assert!(!dbg.contains("new-secret-abc"));
                let secrets = args.resolve_secret_env()?.ok_or("missing secret_env")?;
                assert_eq!(
                    secrets.get("ROTATED_KEY").map(String::as_str),
                    Some("new-secret-abc")
                );
            }
            other => return Err(format!("unexpected patch parse: {other:?}").into()),
        }

        let conflict_patch = EmbodiedCli::try_parse_from([
            "om-embodied",
            "body",
            "patch",
            "minecraft",
            "--secret-env",
            "SAME_KEY=val",
            "--unset-secret-env",
            "SAME_KEY",
        ])?;
        match conflict_patch.command {
            EmbodiedCommand::Body {
                action: BodyCommand::Patch(args),
            } => assert!(
                args.resolve_secret_env().is_err(),
                "setting and unsetting the same key must fail"
            ),
            other => return Err(format!("unexpected conflict patch parse: {other:?}").into()),
        }
        Ok(())
    }

    #[test]
    fn cli_body_ui_renders_disabled_and_secret_env_keys() {
        let summary = BodySummary {
            spec: BodySpec {
                id: "minecraft".to_owned(),
                display_name: Some("Minecraft".to_owned()),
                transport: BodyTransportSpec::Stdio {
                    command: "npx".to_owned(),
                    args: vec!["-y".to_owned(), "@omachine/body-minecraft".to_owned()],
                    cwd: None,
                    env: BTreeMap::new(),
                },
                enabled: false,
                default_cerebellum_id: None,
                cerebellum_disabled: false,
                force_require_safety_unlock: false,
                hysteresis_override: None,
                max_rate_hz_override: None,
                created_at_ms: 0,
                updated_at_ms: 0,
            },
            has_token: false,
            secret_env_keys: vec!["API_TOKEN".to_owned(), "MC_SECRET".to_owned()],
            online: false,
            handshake: None,
            dynamic_group_name: None,
            session: SessionSnapshot {
                body_id: "minecraft".to_owned(),
                display_name: "Minecraft".to_owned(),
                kind_label: None,
                online: false,
                state: SessionState::Detached,
                bound_bot_id: None,
                disconnect_policy: om_ext_embodied::DisconnectPolicy::Stop,
                require_safety_unlock: false,
                safety_locked: false,
                operator_safety_locked: false,
                body_safety_locked: false,
                active_cerebellum_id: None,
                directive_revision: 0,
                directive: None,
                dynamic_group_name: None,
                namespaced_group_name: None,
                last_perception_sequence: 0,
                last_perception_at_ms: None,
                last_summary_preview: None,
                total_steps: 0,
                steady_state_continued_ticks: 0,
                stale_dropped_steps: 0,
                total_escalations: 0,
                hold_reason: None,
            },
            grace_expires_at_ms: None,
        };
        let list_rendered = ui::render_body_list(
            &BodyListResponse {
                bodies: vec![summary.clone()],
            },
            ColorMode::Plain,
        );
        assert!(list_rendered.contains("disabled"));
        let detail_rendered = ui::render_body_detail(&summary, ColorMode::Plain);
        assert!(detail_rendered.contains("no (disabled)"));
        assert!(detail_rendered.contains("API_TOKEN, MC_SECRET"));
    }
}
