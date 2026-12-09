// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

#[cfg(feature = "client")]
mod client_ui_tests {
    use std::collections::BTreeMap;

    use clap::{CommandFactory as _, Parser as _};
    use host::theme::ColorMode;
    use om_ext_embodied::cli::{
        CerebellumCommand, CliReasoningEffort, EmbodiedCli, EmbodiedCommand, ui,
    };
    use om_ext_embodied::{
        ActionMode, BodyListResponse, BodyTokenCreateResponse, CerebellumListResponse,
        CerebellumProtocol, CerebellumTestReport, EmbodiedStatusReport, HysteresisDecisionKind,
        SessionListResponse, SessionSnapshot, SessionState, SessionTraceEntry,
        SessionTraceResponse,
    };
    use proto::ReasoningEffort;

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
                "openai-structured",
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
                "openai-structured",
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
    fn cli_ui_renderers_produce_clean_tables_without_panicking() {
        let status = EmbodiedStatusReport {
            source_id: "ext:embodied".to_owned(),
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
                cerebellum_id: "c1".to_owned(),
                protocol: CerebellumProtocol::DjevEvaluate,
                ok: true,
                latency_ms: 42,
                message: "ok".to_owned(),
            },
            ColorMode::Plain,
        );
        assert!(probe.contains("PASS"));
        assert!(probe.contains("42ms"));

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
            require_safety_unlock: false,
            safety_locked: false,
            active_cerebellum_id: Some("c1".to_owned()),
            directive_revision: 3,
            directive: None,
            dynamic_group_name: None,
            namespaced_group_name: None,
            last_perception_sequence: 10,
            last_perception_at_ms: None,
            last_summary_preview: Some("idle".to_owned()),
            total_steps: 5,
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
                    timestamp_ms: 1000,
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
                    disposition: HysteresisDecisionKind::Executed,
                    execute_sequence: Some(1),
                    escalation_code: None,
                    note: None,
                }],
            },
            ColorMode::Plain,
        );
        assert!(trace.contains("opt_1"));
        assert!(trace.contains("0.92"));
    }
}
