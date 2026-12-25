// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Full closed-loop end-to-end integration test: boots a real in-process `o-machine-server`
//! (`ServerDaemon`) with a deterministic scripted `Oracle`, then exercises `o-machine` CLI
//! pairing (`pair join`), Control Plane operations (`status`, `model`, `config`, `slot`,
//! `identity`, `pair create/list/revoke`, `token`, `bot`, `events`, `usage`), multimodal
//! `ask --attach`, and `blob head/download/sweep`.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use clap::Parser as _;
use host::theme::ColorMode;
use kernel::CancelToken;
use kernel::oracle::{FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle};
use kernel::store::BlobStore;
use kernel::telemetry::Usage;
use o_machine_cli::cli::ask::{AskRequest, execute_ask};
use o_machine_cli::cli::pair::execute_pair_join;
use o_machine_cli::cli::{Cli, dispatch};
use o_machine_cli::{ClientLayout, ConnectionTarget, MachineStore, TargetOptions};
use o_machine_server::{DaemonConfig, DaemonStartOptions, ServerDaemon, StartupPairingPolicy};
use proto::capability::CapabilityCall;
use proto::event::{AssistantTurn, EventKind, Part, Priority};
use serde_json::json;

use crate::TestResult;

static COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Result<Self, std::io::Error> {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "o-machine-cli-e2e-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Deterministic scripted Oracle that inspects incoming User parts (including uploaded `Part::Blob`)
/// and replies explicitly via Foreground's `send` builtin on step 1, then finishes cleanly on step 2.
struct ScriptedCliOracle;

#[async_trait]
impl Oracle for ScriptedCliOracle {
    fn model(&self, id: &str) -> Option<ModelSpec> {
        Some(ModelSpec::fallback(id))
    }

    fn models(&self) -> Vec<ModelSpec> {
        vec![ModelSpec::fallback("default"), ModelSpec::fallback("fast")]
    }

    async fn infer(
        &self,
        req: InferRequest<'_>,
        _blobs: &dyn BlobStore,
        _cancel: &CancelToken,
        on_delta: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        let already_sent = req
            .context
            .items
            .last()
            .is_some_and(|item| matches!(item, EventKind::CapabilityResult { .. }));

        if already_sent {
            return Ok(InferOutcome {
                turn: AssistantTurn {
                    parts: Vec::new(),
                    reasoning: Vec::new(),
                    calls: Vec::new(),
                },
                usage: fake_usage(req.model),
                finish_reason: FinishReason::Stop,
            });
        }

        let (target_source, source_header, blob_count, prompt_text) =
            extract_latest_user_info(&req.context.items);
        on_delta(InferDelta::Reasoning("Preparing concise reply...\n"));

        let reply = format!("Echo({blob_count} attachment · {source_header}): {prompt_text}");
        let has_send = req.capabilities.iter().any(|c| c.name == "send");
        if !has_send {
            on_delta(InferDelta::Text(&reply));
            return Ok(InferOutcome {
                turn: AssistantTurn {
                    parts: vec![Part::text(reply)],
                    reasoning: Vec::new(),
                    calls: Vec::new(),
                },
                usage: fake_usage(req.model),
                finish_reason: FinishReason::Stop,
            });
        }
        Ok(InferOutcome {
            turn: AssistantTurn {
                parts: Vec::new(),
                reasoning: Vec::new(),
                calls: vec![CapabilityCall::new(
                    "call_send_1",
                    "send",
                    json!({
                        "target": target_source,
                        "text": reply,
                    }),
                )],
            },
            usage: fake_usage(req.model),
            finish_reason: FinishReason::ToolCalls,
        })
    }
}

fn extract_latest_user_info(items: &[EventKind]) -> (String, String, usize, String) {
    for item in items.iter().rev() {
        if let EventKind::User { parts } = item {
            let mut target = String::new();
            let mut full_header = String::new();
            let mut blobs = 0_usize;
            let mut texts = Vec::new();
            for part in parts {
                match part {
                    Part::Blob { .. } => blobs += 1,
                    Part::Text { text } => {
                        let trimmed = text.trim();
                        if trimmed.starts_with("<runtime_snapshot>") {
                            continue;
                        }
                        if let Some(rest) = trimmed
                            .strip_prefix("[source:")
                            .or_else(|| trimmed.strip_prefix("[from:"))
                        {
                            if let Some((header, body)) = rest.split_once(']') {
                                header.trim().clone_into(&mut full_header);
                                if let Some(id_token) = header
                                    .split_whitespace()
                                    .find(|tok| tok.contains(':'))
                                    .map(|tok| {
                                        tok.trim_matches(|c| c == '(' || c == ')' || c == ',')
                                    })
                                {
                                    id_token.clone_into(&mut target);
                                }
                                let body = body.trim();
                                if !body.is_empty() {
                                    texts.push(body);
                                }
                            }
                        } else if !trimmed.is_empty() {
                            texts.push(trimmed);
                        }
                    }
                    Part::Data { .. } => {}
                }
            }
            if !texts.is_empty() || blobs > 0 {
                return (target, full_header, blobs, texts.join(" "));
            }
        }
    }
    (String::new(), String::new(), 0, String::new())
}

fn fake_usage(model: &str) -> Usage {
    Usage {
        model: model.to_owned(),
        vendor: "scripted".to_owned(),
        input_tokens: 42,
        cached_read_tokens: 0,
        cached_write_tokens: 0,
        output_tokens: 12,
        reasoning_tokens: 6,
        cost_usd: Some(0.0002),
        ttft_ms: Some(5),
        latency_ms: 15,
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn cli_closed_loop_pairing_ask_blob_and_control_plane_against_live_server() -> TestResult {
    let server_dir = TempDir::new("server")?;
    let cli_dir = TempDir::new("cli")?;
    let sample_file = cli_dir.0.join("notes.txt");
    let sample_bytes = b"O-Machine multimodal attachment test payload!\n";
    fs::write(&sample_file, sample_bytes)?;

    let mut srv_cfg = DaemonConfig::default();
    "127.0.0.1:0".clone_into(&mut srv_cfg.server.bind);
    srv_cfg.storage = o_machine_server::StorageSection::InMemory {};
    let daemon = ServerDaemon::start(DaemonStartOptions {
        data_dir: server_dir.0.clone(),
        config: srv_cfg,
        startup_pairing: StartupPairingPolicy::AutoIfNoTokens,
        oracle_override: Some(Arc::new(ScriptedCliOracle)),
    })
    .await?;

    let startup_pair = daemon
        .startup_pairing()
        .ok_or("expected startup pairing ticket")?
        .clone();

    let target_opts = TargetOptions {
        cli_dir: cli_dir.0.clone(),
        machine: None,
        endpoint: None,
        token: None,
        allow_insecure_http: false,
    };

    // 1. Pair CLI via `pair join` -> verifies MachineId, derives `cli:<slug>` SourceId, and saves 0600 token.
    let (alias, profile) = execute_pair_join(
        &target_opts,
        &startup_pair.uri,
        Some("local"),
        Some("CLI Integration Test".to_owned()),
        None,
    )
    .await?;
    assert_eq!(alias, "local");
    assert_eq!(profile.machine_id, *daemon.machine_id());
    assert_eq!(profile.source_id.as_str(), "cli:cli-integration-test");
    assert_eq!(
        profile.device_label.as_deref(),
        Some("CLI Integration Test")
    );
    assert_eq!(profile.planes, proto::PlaneAccess::FULL);

    let cli_dir_str = cli_dir.0.to_string_lossy().to_string();

    // 2. Drive Control Plane commands through full CLI dispatch (`status`, `model`, `config`, `slot`, `identity`).
    for argv in [
        vec!["om", "--cli-dir", &cli_dir_str, "status", "--json"],
        vec!["om", "--cli-dir", &cli_dir_str, "model", "list"],
        vec!["om", "--cli-dir", &cli_dir_str, "config", "show"],
        vec![
            "om",
            "--cli-dir",
            &cli_dir_str,
            "config",
            "patch",
            "--bot-model",
            "fast",
            "--control-max-hops",
            "6",
        ],
        vec!["om", "--cli-dir", &cli_dir_str, "control", "list"],
        vec!["om", "--cli-dir", &cli_dir_str, "control", "list", "--json"],
        vec![
            "om",
            "--cli-dir",
            &cli_dir_str,
            "slot",
            "set",
            "persona",
            "Be crisp.",
            "--exposure",
            "foreground",
        ],
        vec!["om", "--cli-dir", &cli_dir_str, "slot", "list"],
        vec!["om", "--cli-dir", &cli_dir_str, "slot", "delete", "persona"],
        vec!["om", "--cli-dir", &cli_dir_str, "identity", "show"],
        vec![
            "om",
            "--cli-dir",
            &cli_dir_str,
            "identity",
            "update",
            "--name",
            "Eric's Local Core",
            "--handle",
            "eric.local",
        ],
        vec!["om", "--cli-dir", &cli_dir_str, "token", "list"],
        vec!["om", "--cli-dir", &cli_dir_str, "bot", "list"],
        vec!["om", "--cli-dir", &cli_dir_str, "config", "env"],
        vec!["om", "--cli-dir", &cli_dir_str, "machine", "list"],
    ] {
        let parsed = Cli::try_parse_from(argv)?;
        dispatch(parsed).await?;
    }

    // Verify local cached metadata synced after `identity update`.
    let store = MachineStore::from_layout(&ClientLayout::new(&cli_dir.0));
    let updated_local = store.load_machine(Some("local"))?;
    assert_eq!(
        updated_local.profile.display_name.as_deref(),
        Some("Eric's Local Core")
    );
    assert_eq!(updated_local.profile.handle.as_deref(), Some("eric.local"));

    // 3. Verify server-side TokenStore persisted `label`, then mint both an open peer ticket and a pinned ticket.
    let target = ConnectionTarget::resolve(&target_opts)?;
    let tokens = target.client.tokens().list().await?;
    assert!(tokens.iter().any(|t| {
        t.persisted
            && t.policy.source_id == profile.source_id
            && t.policy.label.as_deref() == Some("CLI Integration Test")
    }));

    let created = target
        .client
        .pairing()
        .create(&sdk::CreatePairingRequest::data_only(Some(
            proto::SourceId::new("phone:eric")?,
        )))
        .await?;
    assert_eq!(target.client.pairing().list().await?.len(), 1);
    dispatch(Cli::try_parse_from([
        "om",
        "--cli-dir",
        &cli_dir_str,
        "pair",
        "revoke",
        &created.summary.ticket_id,
    ])?)
    .await?;
    let tickets = target.client.pairing().list().await?;
    assert!(
        tickets.is_empty(),
        "expected no pairing tickets after revoke: {tickets:?}"
    );

    // 4. Execute multimodal `ask` with real local `--attach` file -> receives explicit Foreground reply.
    let ask_outcome = execute_ask(
        &target,
        &AskRequest {
            prompt: Some("Inspect attached note"),
            attachments: std::slice::from_ref(&sample_file),
            priority: Priority::High,
            reply_to: None,
            timeout: Duration::from_secs(10),
            show_thinking_stderr: false,
            mode: ColorMode::Plain,
        },
    )
    .await?;
    assert!(ask_outcome.ack_event_id > 0);
    assert_eq!(
        ask_outcome.text,
        format!(
            "Echo(1 attachment · cli:cli-integration-test (cli, \"CLI Integration Test\") #{}): Inspect attached note",
            ask_outcome.ack_event_id
        )
    );

    // 4b. Execute `ask --reply-to <ack_event_id>` -> succeeds and Foreground sees `reply_to=#<id>`.
    let reply_outcome = execute_ask(
        &target,
        &AskRequest {
            prompt: Some("Follow up on attached note"),
            attachments: &[],
            priority: Priority::High,
            reply_to: Some(ask_outcome.ack_event_id),
            timeout: Duration::from_secs(10),
            show_thinking_stderr: false,
            mode: ColorMode::Plain,
        },
    )
    .await?;
    assert_eq!(
        reply_outcome.text,
        format!(
            "Echo(0 attachment · cli:cli-integration-test (cli, \"CLI Integration Test\") #{} reply_to=#{}): Follow up on attached note",
            reply_outcome.ack_event_id, ask_outcome.ack_event_id
        )
    );

    // 4c. Invalid `--reply-to` fails immediately on pre-Ack server rejection (never stalls until timeout).
    let bad_reply = execute_ask(
        &target,
        &AskRequest {
            prompt: Some("Reply to missing event"),
            attachments: &[],
            priority: Priority::High,
            reply_to: Some(999_999),
            timeout: Duration::from_secs(10),
            show_thinking_stderr: false,
            mode: ColorMode::Plain,
        },
    )
    .await;
    let err = bad_reply
        .err()
        .ok_or("expected invalid --reply-to to fail immediately")?;
    assert!(
        !matches!(
            err,
            o_machine_cli::CliError::Gateway(sdk::GatewayError::Timeout(_))
        ),
        "invalid --reply-to must fail on server rejection rather than timing out: {err}"
    );
    assert!(
        matches!(
            err,
            o_machine_cli::CliError::Gateway(sdk::GatewayError::Http { .. })
        ),
        "expected server stream error rejection for invalid --reply-to, got: {err}"
    );

    // 5. Inspect channel events, locate uploaded BlobId, verify `blob head` and `blob download` byte-for-byte.
    let channel_timeline = format!("channel:{}", target.source_id);
    let events = target
        .client
        .timeline()
        .events_since(&channel_timeline, 0, Some(20))
        .await?
        .events;
    assert!(events.len() >= 2);
    let uploaded_blob_id = events
        .iter()
        .find_map(|ev| match &ev.kind {
            EventKind::User { parts } => parts.iter().find_map(|p| match p {
                Part::Blob { id, .. } => Some(id.clone()),
                _ => None,
            }),
            _ => None,
        })
        .ok_or("expected uploaded Part::Blob on channel timeline")?;

    let download_out = cli_dir.0.join("downloaded.txt");
    let download_out_str = download_out.to_string_lossy().to_string();
    let blob_id_str = uploaded_blob_id.to_string();
    for argv in [
        vec![
            "om",
            "--cli-dir",
            &cli_dir_str,
            "blob",
            "head",
            &blob_id_str,
        ],
        vec![
            "om",
            "--cli-dir",
            &cli_dir_str,
            "blob",
            "download",
            &blob_id_str,
            "--out",
            &download_out_str,
        ],
        vec!["om", "--cli-dir", &cli_dir_str, "blob", "sweep"],
        vec![
            "om",
            "--cli-dir",
            &cli_dir_str,
            "events",
            "list",
            "--timeline",
            "channel",
        ],
        vec!["om", "--cli-dir", &cli_dir_str, "usage"],
        vec!["om", "--cli-dir", &cli_dir_str, "usage", "--list"],
    ] {
        dispatch(Cli::try_parse_from(argv)?).await?;
    }
    assert_eq!(fs::read(&download_out)?, sample_bytes);

    // 6. Verify usage recorded our scripted inference calls cleanly.
    let usage = target
        .client
        .telemetry()
        .usage_summary(None, None, None)
        .await?;
    assert!(usage.calls >= 2);
    assert!(usage.input_tokens >= 84);

    // 7. Exercise `om bot spawn`, `om bot talk`, `om bot inspect --events`, and `om events list --before/--since`.
    verify_bot_cli_and_bidirectional_events(&target, &cli_dir_str).await?;

    // 8. Exercise Client-Ready Core Surface CLI subcommands (`token whoami`, `control`, `blob upload/presign`,
    //    `events get/search`, `timeline`, `host doctor`, `state`, `trace`, `hook`).
    verify_client_ready_core_surface_cli(&cli_dir_str, &blob_id_str, &download_out).await?;

    daemon.shutdown().await?;
    Ok(())
}

async fn verify_client_ready_core_surface_cli(
    cli_dir_str: &str,
    blob_id_str: &str,
    sample_file: &std::path::Path,
) -> TestResult {
    let sample_file_str = sample_file.to_string_lossy().to_string();
    for tail in [
        &["--json", "token", "whoami"][..],
        &["control", "list", "--scope", "kernel"],
        &["control", "inspect", "timeline"],
        &["--json", "control", "call", "token.whoami"],
        &["--json", "blob", "upload", &sample_file_str],
        &["--json", "blob", "presign", blob_id_str, "--attachment"],
        &[
            "events",
            "get",
            "1",
            "--timeline",
            "foreground",
            "--around",
            "1",
        ],
        &[
            "events",
            "search",
            "hello",
            "--timeline",
            "foreground",
            "--limit",
            "5",
        ],
        &["timeline", "context", "--timeline", "foreground"],
        &["timeline", "surface", "--timeline", "foreground"],
        &["timeline", "channels"],
        &["host", "doctor"],
        &["state", "set", "cli:e2e:flag", r#"{"ready":true}"#],
        &["state", "get", "cli:e2e:flag"],
        &["state", "scan", "--prefix", "cli:e2e:"],
        &["state", "delete", "cli:e2e:flag"],
        &["trace", "list", "--limit", "5"],
        &["hook", "list"],
    ] {
        let mut argv = vec!["om", "--cli-dir", cli_dir_str];
        argv.extend_from_slice(tail);
        dispatch(Cli::try_parse_from(argv)?).await?;
    }
    Ok(())
}

async fn verify_bot_cli_and_bidirectional_events(
    target: &ConnectionTarget,
    cli_dir_str: &str,
) -> TestResult {
    let spawned = target
        .client
        .bots()
        .spawn(
            &sdk::BotSpawnRequest::new("cli-coder", "CLI end-to-end bot")
                .with_parts(vec![Part::text("hello bot")]),
        )
        .await?;
    let spawned_id = spawned.id.to_string();
    let bot_timeline = format!("bot:{spawned_id}");
    wait_for_bot_events(&target.client, &bot_timeline, 2).await?;

    dispatch(Cli::try_parse_from([
        "om",
        "--cli-dir",
        cli_dir_str,
        "bot",
        "talk",
        &spawned_id,
        "second message",
        "--idempotency-key",
        "cli-e2e-idem-1",
    ])?)
    .await?;
    wait_for_bot_events(&target.client, &bot_timeline, 4).await?;
    // Duplicate idempotency key must be a no-op (event count remains 4).
    dispatch(Cli::try_parse_from([
        "om",
        "--cli-dir",
        cli_dir_str,
        "bot",
        "talk",
        &spawned_id,
        "second message duplicate",
        "--idempotency-key",
        "cli-e2e-idem-1",
    ])?)
    .await?;
    let after_dup = target
        .client
        .timeline()
        .events_since(&bot_timeline, 0, Some(20))
        .await?;
    assert_eq!(after_dup.events.len(), 4);

    let oldest_latest_id = after_dup.events[after_dup.events.len() - 2].id.to_string();
    verify_bot_cli_patch_and_close(
        target,
        cli_dir_str,
        &spawned.id,
        &bot_timeline,
        &oldest_latest_id,
    )
    .await
}

async fn verify_bot_cli_patch_and_close(
    target: &ConnectionTarget,
    cli_dir_str: &str,
    bot_id: &proto::BotId,
    bot_timeline: &str,
    oldest_latest_id: &str,
) -> TestResult {
    let spawned_id = bot_id.to_string();
    let privacy_layer = r#"privacy={"static_slots":{"mode":"allow_only","allow":[]}}"#;
    let temp_layer = r#"temp={"before_infer_hooks":{"mode":"allow_only","allow":[]}}"#;
    for argv in [
        vec![
            "om",
            "--cli-dir",
            cli_dir_str,
            "bot",
            "patch",
            &spawned_id,
            "--name",
            "cli-coder-v2",
            "--role",
            "Updated CLI bot",
            "--group",
            "node_cloud_ws",
            "--layer",
            privacy_layer,
            "--layer",
            temp_layer,
            "--in-roster",
            "false",
        ],
        vec![
            "om",
            "--cli-dir",
            cli_dir_str,
            "bot",
            "patch",
            &spawned_id,
            "--clear-layer",
            "temp",
        ],
        vec![
            "om",
            "--cli-dir",
            cli_dir_str,
            "bot",
            "list",
            "--in-roster",
            "false",
        ],
        vec![
            "om",
            "--cli-dir",
            cli_dir_str,
            "bot",
            "inspect",
            &spawned_id,
            "--events",
            "2",
        ],
        vec![
            "om",
            "--cli-dir",
            cli_dir_str,
            "events",
            "list",
            "--timeline",
            bot_timeline,
            "--before",
            oldest_latest_id,
            "--limit",
            "2",
        ],
        vec!["om", "--cli-dir", cli_dir_str, "bot", "close", &spawned_id],
    ] {
        dispatch(Cli::try_parse_from(argv)?).await?;
    }
    let final_bot = target
        .client
        .bots()
        .get(bot_id)
        .await?
        .ok_or("expected patched bot")?;
    assert_eq!(final_bot.name, "cli-coder-v2");
    assert_eq!(final_bot.role, "Updated CLI bot");
    assert!(!final_bot.policy.in_roster);
    assert!(
        final_bot
            .policy
            .layers
            .contains_key(sdk::MOUNT_POLICY_LAYER)
    );
    assert!(final_bot.policy.layers.contains_key("privacy"));
    assert!(!final_bot.policy.layers.contains_key("temp"));
    assert!(!final_bot.policy.allows_static_slot("persona"));
    Ok(())
}

async fn wait_for_bot_events(
    client: &sdk::OMachineClient,
    timeline: &str,
    min_count: usize,
) -> TestResult {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let page = client
            .timeline()
            .events_before(timeline, None, Some(min_count + 2))
            .await?;
        if page.events.len() >= min_count {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!("timed out waiting for {min_count} events on {timeline}").into());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

struct BlockingOracle {
    started: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl Oracle for BlockingOracle {
    async fn infer(
        &self,
        req: InferRequest<'_>,
        _blobs: &dyn BlobStore,
        cancel: &CancelToken,
        _on_delta: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        self.started.notify_one();
        cancel.cancelled().await;
        Ok(InferOutcome {
            turn: AssistantTurn {
                parts: Vec::new(),
                reasoning: Vec::new(),
                calls: Vec::new(),
            },
            usage: fake_usage(req.model),
            finish_reason: FinishReason::Cancelled,
        })
    }

    fn model(&self, id: &str) -> Option<ModelSpec> {
        Some(ModelSpec::fallback(id))
    }

    fn models(&self) -> Vec<ModelSpec> {
        vec![ModelSpec::fallback("default")]
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ask_fails_with_error_when_server_closes_before_turn_end() -> TestResult {
    let server_dir = TempDir::new("ask-eof-srv")?;
    let cli_dir = TempDir::new("ask-eof-cli")?;
    let started = Arc::new(tokio::sync::Notify::new());

    let mut cfg = DaemonConfig::default();
    cfg.server.bind = "127.0.0.1:0".to_owned();
    cfg.storage = o_machine_server::StorageSection::InMemory {};
    cfg.oracle.discover_from_env = false;

    let daemon = ServerDaemon::start(DaemonStartOptions {
        data_dir: server_dir.0.clone(),
        config: cfg,
        startup_pairing: StartupPairingPolicy::AutoIfNoTokens,
        oracle_override: Some(Arc::new(BlockingOracle {
            started: Arc::clone(&started),
        })),
    })
    .await?;

    let pair_uri = daemon
        .startup_pairing()
        .ok_or("expected startup pairing ticket")?
        .uri
        .clone();
    let target_opts = TargetOptions {
        cli_dir: cli_dir.0.clone(),
        machine: None,
        endpoint: None,
        token: None,
        allow_insecure_http: false,
    };
    let _ = execute_pair_join(&target_opts, &pair_uri, Some("eof-test"), None, None).await?;
    let target = ConnectionTarget::resolve(&target_opts)?;

    // Trigger server shutdown right after inference starts so the WS closes mid-turn.
    let started_wait = Arc::clone(&started);
    let shutdown_task = tokio::spawn(async move {
        started_wait.notified().await;
        daemon.shutdown().await
    });

    let ask_res = execute_ask(
        &target,
        &AskRequest {
            prompt: Some("will disconnect mid-turn"),
            attachments: &[],
            priority: Priority::High,
            reply_to: None,
            timeout: Duration::from_secs(10),
            show_thinking_stderr: false,
            mode: ColorMode::Plain,
        },
    )
    .await;
    let _ = shutdown_task.await?;

    assert!(
        ask_res.is_err(),
        "om ask must return an error when server closes WS before turn finishes"
    );
    Ok(())
}

fn write_sample_skill_fixtures(
    root: &std::path::Path,
) -> Result<(PathBuf, PathBuf), std::io::Error> {
    let skill_dir = root.join("pdf-editor");
    fs::create_dir_all(skill_dir.join("scripts"))?;
    fs::create_dir_all(skill_dir.join("references"))?;
    fs::create_dir_all(skill_dir.join(".git"))?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: pdf-editor\ndescription: Build and audit PDFs\n---\n# PDF Editor v1\n",
    )?;
    fs::write(skill_dir.join("scripts/render.sh"), "#!/bin/sh\necho ok\n")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(
            skill_dir.join("scripts/render.sh"),
            fs::Permissions::from_mode(0o755),
        )?;
    }
    fs::write(skill_dir.join("references/guide.md"), "# Guide\n")?;
    fs::write(skill_dir.join(".git/HEAD"), "ref: refs/heads/main\n")?;

    let single_md = root.join("quick-note.md");
    fs::write(
        &single_md,
        "---\ndescription: Quick note template\n---\n# Quick Note\n",
    )?;
    Ok((skill_dir, single_md))
}

async fn run_cli(cli_dir_str: &str, subcmd: &[&str]) -> TestResult {
    let mut cmd = vec!["om", "--cli-dir", cli_dir_str];
    cmd.extend_from_slice(subcmd);
    dispatch(Cli::try_parse_from(cmd)?).await?;
    Ok(())
}

#[tokio::test]
async fn cli_skill_lifecycle_and_bot_skill_mount_dimension_preservation() -> TestResult {
    let server_dir = TempDir::new("skill-srv")?;
    let cli_dir = TempDir::new("skill-cli")?;
    let (skill_dir, single_md) = write_sample_skill_fixtures(&cli_dir.0)?;

    let mut srv_cfg = DaemonConfig::default();
    "127.0.0.1:0".clone_into(&mut srv_cfg.server.bind);
    srv_cfg.storage = o_machine_server::StorageSection::InMemory {};
    let daemon = ServerDaemon::start(DaemonStartOptions {
        data_dir: server_dir.0.clone(),
        config: srv_cfg,
        startup_pairing: StartupPairingPolicy::AutoIfNoTokens,
        oracle_override: Some(Arc::new(ScriptedCliOracle)),
    })
    .await?;

    let pair_uri = daemon
        .startup_pairing()
        .ok_or("expected startup pairing ticket")?
        .uri
        .clone();
    let target_opts = TargetOptions {
        cli_dir: cli_dir.0.clone(),
        machine: None,
        endpoint: None,
        token: None,
        allow_insecure_http: false,
    };
    let _ = execute_pair_join(&target_opts, &pair_uri, Some("local"), None, None).await?;
    let target = ConnectionTarget::resolve(&target_opts)?;
    let cli_dir_str = cli_dir.0.to_string_lossy().to_string();
    let skill_dir_str = skill_dir.to_string_lossy().to_string();
    let single_md_str = single_md.to_string_lossy().to_string();

    run_cli(&cli_dir_str, &["skill", "install", &skill_dir_str]).await?;
    run_cli(&cli_dir_str, &["skill", "install", &single_md_str]).await?;
    run_cli(&cli_dir_str, &["skill", "list"]).await?;
    run_cli(&cli_dir_str, &["skill", "list", "--json"]).await?;
    run_cli(
        &cli_dir_str,
        &["skill", "inspect", "pdf-editor", "--content"],
    )
    .await?;
    run_cli(
        &cli_dir_str,
        &[
            "skill",
            "inspect",
            "pdf-editor",
            "--content",
            "references/guide.md",
        ],
    )
    .await?;

    let pdf_rec = target
        .client
        .skills()
        .get("pdf-editor")
        .await?
        .ok_or("expected pdf-editor installed")?;
    assert_eq!(pdf_rec.description, "Build and audit PDFs");
    assert_eq!(pdf_rec.files.len(), 3);
    assert!(pdf_rec.files.iter().all(|f| !f.path.starts_with(".git")));
    #[cfg(unix)]
    assert!(
        pdf_rec
            .files
            .iter()
            .any(|f| f.path == "scripts/render.sh" && f.executable)
    );
    let note_rec = target
        .client
        .skills()
        .get("quick-note")
        .await?
        .ok_or("expected quick-note installed")?;
    assert_eq!(note_rec.description, "Quick note template");

    verify_cli_bot_skill_mount_merge(&target, &cli_dir_str).await?;

    run_cli(&cli_dir_str, &["skill", "delete", "pdf-editor"]).await?;
    run_cli(&cli_dir_str, &["skill", "delete", "quick-note"]).await?;
    let after_del = target.client.skills().list(None).await?;
    assert!(
        after_del.skills.is_empty(),
        "expected empty skills after delete: {:?}",
        after_del.skills
    );
    daemon.shutdown().await?;
    Ok(())
}

async fn fetch_bot_policy(
    target: &ConnectionTarget,
    bot_id: &proto::BotId,
) -> Result<sdk::BotPolicy, Box<dyn std::error::Error>> {
    Ok(target
        .client
        .bots()
        .get(bot_id)
        .await?
        .ok_or("missing bot")?
        .policy)
}

async fn verify_cli_bot_skill_mount_merge(
    target: &ConnectionTarget,
    cli_dir_str: &str,
) -> TestResult {
    let spawn_args = [
        "bot",
        "spawn",
        "skill-bot",
        "--role",
        "PDF bot",
        "--group",
        "ws",
        "--skill",
        "pdf-editor",
    ];
    run_cli(cli_dir_str, &spawn_args).await?;

    let bots = target.client.bots().roster().await?;
    let bot_id = bots
        .iter()
        .find(|b| b.name == "skill-bot")
        .ok_or("expected spawned skill-bot")?
        .id
        .clone();
    let id_str = bot_id.to_string();

    let p0 = fetch_bot_policy(target, &bot_id).await?;
    assert!(p0.allows_capability("ws__exec", "ws", None));
    assert!(!p0.allows_capability("other__exec", "other", None));
    assert!(p0.allows_skill("pdf-editor", None) && !p0.allows_skill("quick-note", None));

    // Patching `--skill` alone preserves `--group ws` in `"mount"`.
    let patch_skills = [
        "bot",
        "patch",
        &id_str,
        "--skill",
        "pdf-editor",
        "--skill",
        "quick-note",
    ];
    run_cli(cli_dir_str, &patch_skills).await?;
    let p1 = fetch_bot_policy(target, &bot_id).await?;
    assert!(p1.allows_capability("ws__exec", "ws", None));
    assert!(!p1.allows_capability("other__exec", "other", None));
    assert!(p1.allows_skill("pdf-editor", None) && p1.allows_skill("quick-note", None));

    // `--clear-groups` clears capability restriction while preserving `skills`.
    run_cli(cli_dir_str, &["bot", "patch", &id_str, "--clear-groups"]).await?;
    let p2 = fetch_bot_policy(target, &bot_id).await?;
    assert!(p2.allows_capability("other__exec", "other", None));
    assert!(p2.allows_skill("pdf-editor", None) && !p2.allows_skill("unmounted", None));

    // `--clear-skills` removes the now-empty `"mount"` layer completely.
    run_cli(cli_dir_str, &["bot", "patch", &id_str, "--clear-skills"]).await?;
    let p3 = fetch_bot_policy(target, &bot_id).await?;
    assert!(!p3.layers.contains_key(sdk::MOUNT_POLICY_LAYER));
    assert!(p3.allows_skill("unmounted", None));
    Ok(())
}

#[derive(Clone, Default)]
struct MockSseGate {
    armed: Arc<AtomicBool>,
    started: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}

async fn read_http_head(stream: &mut tokio::net::TcpStream) -> std::io::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt as _;

    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0_u8; 1024];
    while buf.len() < 8 * 1024 {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    Ok(buf)
}

async fn spawn_mock_openai_sse_server(
    gate: MockSseGate,
) -> Result<(String, tokio::task::JoinHandle<()>), std::io::Error> {
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;

    let mock_listener = TcpListener::bind("127.0.0.1:0").await?;
    let mock_addr = mock_listener.local_addr()?;
    let mock_url = format!("http://{mock_addr}/v1");
    let mock_task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = mock_listener.accept().await {
            let gate = gate.clone();
            tokio::spawn(async move {
                let Ok(buf) = read_http_head(&mut stream).await else {
                    return;
                };
                if buf.is_empty() {
                    return;
                }
                let req = String::from_utf8_lossy(&buf).to_ascii_lowercase();
                if gate.armed.swap(false, Ordering::SeqCst) {
                    gate.started.notify_one();
                    gate.release.notified().await;
                }
                let resp = if req.contains("authorization: bearer sk-cli-mock") {
                    let sse = concat!(
                        "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hello-cli-watch\"},\"finish_reason\":null}]}\n\n",
                        "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":2}}\n\n",
                        "data: [DONE]\n\n"
                    );
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                        sse.len()
                    )
                } else {
                    let body = r#"{"error":{"message":"unauthorized"}}"#;
                    format!(
                        "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                };
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    Ok((mock_url, mock_task))
}

async fn verify_cli_oracle_commands(cli_dir_str: &str, mock_url: &str) -> TestResult {
    run_cli(
        cli_dir_str,
        &["model", "catalog", "providers", "--query", "openai"],
    )
    .await?;
    run_cli(
        cli_dir_str,
        &["model", "catalog", "models", "openai", "--query", "gpt"],
    )
    .await?;
    run_cli(
        cli_dir_str,
        &[
            "model",
            "probe",
            "cli-v1",
            "--protocol",
            "openai-chat",
            "--base-url",
            mock_url,
            "--api-key",
            "sk-cli-mock",
        ],
    )
    .await?;
    run_cli(
        cli_dir_str,
        &[
            "model",
            "provider",
            "add",
            "climock",
            "--protocol",
            "openai-chat",
            "--base-url",
            mock_url,
            "--api-key",
            "sk-cli-mock",
            "--header",
            "X-Tag:cli",
            "--secret-header",
            "X-Sec:s1",
            "--model",
            "cli-v1",
            "--probe",
            "cli-v1",
        ],
    )
    .await?;
    run_cli(cli_dir_str, &["model", "provider", "list"]).await?;
    run_cli(cli_dir_str, &["model", "provider", "inspect", "climock"]).await?;
    run_cli(
        cli_dir_str,
        &[
            "model",
            "route",
            "set",
            "default",
            "--target",
            "climock/cli-v1",
        ],
    )
    .await?;
    run_cli(cli_dir_str, &["model", "route", "list"]).await?;
    run_cli(cli_dir_str, &["model", "probe", "default"]).await
}

#[tokio::test]
async fn cli_oracle_management_capability_list_status_namespaces_and_bot_watch() -> TestResult {
    let gate = MockSseGate::default();
    let (mock_url, mock_task) = spawn_mock_openai_sse_server(gate.clone()).await?;
    let server_dir = TempDir::new("oracle-cli-srv")?;
    let cli_dir = TempDir::new("oracle-cli-home")?;
    let mut cfg = DaemonConfig::default();
    "127.0.0.1:0".clone_into(&mut cfg.server.bind);
    cfg.oracle.discover_from_env = false;

    let daemon = ServerDaemon::start(DaemonStartOptions {
        data_dir: server_dir.0.clone(),
        config: cfg,
        startup_pairing: StartupPairingPolicy::Always,
        oracle_override: None,
    })
    .await?;
    let pairing = daemon
        .startup_pairing()
        .ok_or("expected startup pairing ticket")?;
    let pair_opts = TargetOptions {
        cli_dir: cli_dir.0.clone(),
        machine: None,
        endpoint: None,
        token: None,
        allow_insecure_http: false,
    };
    let _paired = execute_pair_join(
        &pair_opts,
        &pairing.uri,
        Some("oracle-box"),
        Some("CLI E2E".to_owned()),
        None,
    )
    .await?;

    let cli_dir_str = cli_dir.0.to_string_lossy().into_owned();
    let target = ConnectionTarget::resolve(&TargetOptions {
        cli_dir: cli_dir.0.clone(),
        machine: Some("oracle-box".to_owned()),
        endpoint: None,
        token: None,
        allow_insecure_http: false,
    })?;

    let status = target.client.status().await?;
    let status_text = o_machine_cli::cli::ui::render_status_string(
        "oracle-box",
        &daemon.local_http_url(),
        target.client.active_transport(),
        &status,
        ColorMode::Plain,
    );
    assert!(status_text.contains("Transport"));
    assert!(status_text.contains("Direct HTTP"));
    assert!(status_text.contains("Control Services"));
    assert!(status_text.contains("signals"));
    assert!(status_text.contains("oracle") && status_text.contains("ext"));
    run_cli(&cli_dir_str, &["status"]).await?;
    run_cli(&cli_dir_str, &["capability", "list"]).await?;
    run_cli(&cli_dir_str, &["cap", "list", "--verbose"]).await?;

    verify_cli_oracle_commands(&cli_dir_str, &mock_url).await?;

    run_cli(
        &cli_dir_str,
        &["bot", "spawn", "watch-bot", "--role", "Live watch demo"],
    )
    .await?;
    let bot_id = target
        .client
        .bots()
        .roster()
        .await?
        .into_iter()
        .find(|b| b.name == "watch-bot")
        .ok_or("expected spawned watch-bot")?
        .id
        .to_string();

    verify_live_bot_watch(&cli_dir_str, &daemon, &bot_id, &gate).await?;

    run_cli(&cli_dir_str, &["model", "route", "remove", "default"]).await?;
    run_cli(&cli_dir_str, &["model", "provider", "remove", "climock"]).await?;
    assert_eq!(target.client.oracle().providers().await?, Vec::new());

    mock_task.abort();
    daemon.shutdown().await?;
    Ok(())
}

async fn verify_live_bot_watch(
    cli_dir_str: &str,
    daemon: &ServerDaemon,
    bot_id: &str,
    gate: &MockSseGate,
) -> TestResult {
    gate.armed.store(true, Ordering::SeqCst);
    run_cli(cli_dir_str, &["bot", "talk", bot_id, "ping watch"]).await?;
    tokio::time::timeout(Duration::from_secs(10), gate.started.notified()).await?;

    let subs_before = daemon.kernel().signals().stream_subscriber_count();
    let watch_args = ["bot", "watch", bot_id, "--until-idle"];
    let watch_fut = run_cli(cli_dir_str, &watch_args);
    let release_fut = async {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        while daemon.kernel().signals().stream_subscriber_count() <= subs_before {
            if tokio::time::Instant::now() >= deadline {
                return Err::<(), Box<dyn std::error::Error>>(
                    "timed out waiting for bot watch stream subscription".into(),
                );
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        gate.release.notify_one();
        Ok(())
    };
    Box::pin(tokio::time::timeout(Duration::from_secs(15), async {
        let (watch_res, release_res) = tokio::join!(watch_fut, release_fut);
        release_res?;
        watch_res?;
        Ok::<(), Box<dyn std::error::Error>>(())
    }))
    .await??;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wave1_auto_sync_endpoints_and_token_create_rotate_update_local_store() -> TestResult {
    let srv_dir = TempDir::new("w1-srv")?;
    let cli_dir = TempDir::new("w1-cli")?;

    let mut cfg = DaemonConfig::default();
    cfg.server.bind = "127.0.0.1:0".to_owned();
    cfg.storage = o_machine_server::StorageSection::InMemory {};
    let daemon = ServerDaemon::start(DaemonStartOptions {
        data_dir: srv_dir.0.clone(),
        config: cfg,
        startup_pairing: StartupPairingPolicy::Always,
        oracle_override: Some(Arc::new(ScriptedCliOracle)),
    })
    .await?;

    let pairing = daemon
        .startup_pairing()
        .ok_or("expected startup pairing ticket")?;
    let pair_opts = TargetOptions {
        cli_dir: cli_dir.0.clone(),
        machine: None,
        endpoint: None,
        token: None,
        allow_insecure_http: false,
    };
    let (alias, paired_profile) = execute_pair_join(
        &pair_opts,
        &pairing.uri,
        Some("prod"),
        Some("Wave1 Workstation".to_owned()),
        None,
    )
    .await?;
    assert_eq!(alias, "prod");
    assert_eq!(paired_profile.profile_version, 1);

    let cli_dir_str = cli_dir.0.to_string_lossy().into_owned();
    let store = MachineStore::from_layout(&ClientLayout::new(&cli_dir.0));

    // 1. Simulate remote server domain migration via an independent admin client (profile v1 -> v2).
    let migrated_https = "https://migrated.om.example".to_owned();
    let initial_loaded = store.load_machine(Some("prod"))?;
    let admin_client = sdk::OMachineClient::new(sdk::ClientConfig::new(
        daemon.local_http_url(),
        initial_loaded.token.as_str(),
    ))?;
    let v2 = admin_client
        .identity()
        .update_profile(&proto::identity::IdentityProfilePatch {
            display_name: proto::identity::FieldPatch::Set("Migrated Core".to_owned()),
            handle: proto::identity::FieldPatch::Unchanged,
            endpoints: Some(vec![daemon.local_http_url(), migrated_https.clone()]),
        })
        .await?;
    assert_eq!(v2.profile.version, 2);

    // Normal `om status` command observes `x-o-machine-profile-version: 2`, verifies `/v1/identity`,
    // and automatically persists the migrated endpoint + version into `machines.toml`!
    run_cli(&cli_dir_str, &["status"]).await?;
    let synced = store.load_machine(Some("prod"))?;
    assert_eq!(synced.profile.profile_version, 2);
    assert_eq!(
        synced.profile.display_name.as_deref(),
        Some("Migrated Core")
    );
    assert!(
        synced.profile.endpoints.contains(&migrated_https),
        "expected migrated endpoint persisted in machines.toml: {:?}",
        synced.profile.endpoints
    );

    verify_wave1_token_lifecycle_and_platform(
        &cli_dir.0,
        &cli_dir_str,
        &store,
        &daemon.local_http_url(),
        &daemon,
    )
    .await?;

    daemon.shutdown().await?;
    Ok(())
}

async fn verify_scoped_extension_token_and_pair_cli(cli_dir_str: &str) -> TestResult {
    run_cli(
        cli_dir_str,
        &[
            "token",
            "create",
            "--extension-id",
            "robot",
            "--upcall",
            "capability",
            "--upcall",
            "signal",
            "--syscall",
            "storage",
            "--signal-emit",
            "robot",
            "--label",
            "Lab Robot",
        ],
    )
    .await?;
    run_cli(
        cli_dir_str,
        &[
            "pair",
            "create",
            "--extension-id",
            "cam-node",
            "--upcall",
            "capability",
            "--syscall",
            "storage",
            "--label",
            "Jetson Cam",
        ],
    )
    .await?;
    run_cli(cli_dir_str, &["token", "list"]).await?;
    run_cli(cli_dir_str, &["pair", "list"]).await?;
    Ok(())
}

async fn verify_wave1_token_lifecycle_and_platform(
    cli_dir: &std::path::Path,
    cli_dir_str: &str,
    store: &MachineStore,
    base_url: &str,
    daemon: &ServerDaemon,
) -> TestResult {
    let synced = store.load_machine(Some("prod"))?;
    // 2. `om token create` mints both a scoped CI token and a least-privilege extension token,
    //    and `om pair create` mints a symmetric scoped extension pairing ticket.
    run_cli(
        cli_dir_str,
        &[
            "token",
            "create",
            "--source",
            "cli:ci-runner",
            "--planes",
            "control",
            "--label",
            "CI Runner",
            "--ttl-secs",
            "3600",
        ],
    )
    .await?;
    verify_scoped_extension_token_and_pair_cli(cli_dir_str).await?;

    // 3. `om token rotate` rotates the active paired profile's own token, updates `0600` token file
    //    + `machines.toml`, immediately revokes the old secret, and keeps `om status` working!
    let old_token_id = synced.profile.token_id.clone();
    let old_secret = synced.token.as_str().to_owned();
    run_cli(cli_dir_str, &["token", "rotate"]).await?;

    let after_rotate = store.load_machine(Some("prod"))?;
    assert_ne!(after_rotate.profile.token_id, old_token_id);
    assert_ne!(after_rotate.token.as_str(), old_secret);

    let old_client = sdk::OMachineClient::new(sdk::ClientConfig::new(base_url, &old_secret))?;
    assert!(matches!(
        old_client.status().await,
        Err(sdk::GatewayError::Unauthorized(_))
    ));
    run_cli(cli_dir_str, &["status"]).await?;

    // Platform is populated on authenticated status snapshot and rendered in UI card.
    let target = ConnectionTarget::resolve(&TargetOptions {
        cli_dir: cli_dir.to_path_buf(),
        machine: Some("prod".to_owned()),
        endpoint: None,
        token: None,
        allow_insecure_http: false,
    })?;
    let status = target.client.status().await?;
    assert_eq!(
        status.platform.as_deref(),
        Some(proto::current_platform_target().as_str())
    );
    let rendered = o_machine_cli::cli::ui::render_status_string(
        "prod",
        base_url,
        target.client.active_transport(),
        &status,
        ColorMode::Plain,
    );
    assert!(rendered.contains("Transport"));
    assert!(rendered.contains("Platform"));

    // 4. Unified Signal Bus CLI (`config patch --signal-*`, `signal list`, `signal emit`, `signal watch --limit 1`).
    run_cli(
        cli_dir_str,
        &[
            "config",
            "patch",
            "--signal-max-hops",
            "6",
            "--signal-max-emits-per-minute",
            "300",
        ],
    )
    .await?;
    let cfg = target.client.config().get().await?;
    assert_eq!(cfg.signal_max_hops, 6);
    assert_eq!(cfg.signal_max_emits_per_minute, 300);
    run_cli(cli_dir_str, &["config", "show"]).await?;
    run_cli(cli_dir_str, &["signal", "list"]).await?;

    verify_signal_watch_receives_emit(cli_dir_str, daemon).await?;

    verify_cli_hardening_slots_signal_file_and_idle_watch(cli_dir, cli_dir_str, &target).await
}

async fn verify_signal_watch_receives_emit(cli_dir_str: &str, daemon: &ServerDaemon) -> TestResult {
    let sessions_before = daemon.kernel().metrics().snapshot().active_signal_sessions;
    let watch_fut = Box::pin(run_cli(
        cli_dir_str,
        &[
            "signal",
            "watch",
            "--topic",
            "custom",
            "--pattern",
            "cli-e2e.*",
            "--limit",
            "1",
            "--json",
        ],
    ));
    tokio::time::timeout(Duration::from_secs(15), async {
        tokio::select! {
            watch_res = watch_fut => watch_res,
            emit_err = async {
                let wait_deadline = tokio::time::Instant::now() + Duration::from_secs(15);
                while daemon.kernel().metrics().snapshot().active_signal_sessions <= sessions_before {
                    if tokio::time::Instant::now() >= wait_deadline {
                        return Box::<dyn std::error::Error>::from(
                            "timed out waiting for signal watch subscriber",
                        );
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                let mut ticker = tokio::time::interval(Duration::from_millis(250));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    ticker.tick().await;
                    if let Err(err) = run_cli(
                        cli_dir_str,
                        &["signal", "emit", "cli-e2e.ping", r#"{"ok":true}"#, "--json"],
                    )
                    .await
                    {
                        return err;
                    }
                }
            } => Err(emit_err),
        }
    })
    .await??;
    Ok(())
}

async fn verify_cli_hardening_slots_signal_file_and_idle_watch(
    cli_dir: &std::path::Path,
    cli_dir_str: &str,
    target: &ConnectionTarget,
) -> TestResult {
    // P2-3 CLI hardening: `om slot set` preserves exposure when `--exposure` is omitted,
    // `om signal emit --file <path>` loads JSON from disk, and `om bot watch --until-idle`
    // exits immediately on an already-Idle Bot without TOCTOU hang.
    run_cli(
        cli_dir_str,
        &["slot", "set", "style", "v1", "--exposure", "foreground"],
    )
    .await?;
    run_cli(cli_dir_str, &["slot", "set", "style", "v2"]).await?;
    let slots = target.client.slots().list().await?;
    let style_slot = slots
        .iter()
        .find(|s| s.slot_id == "style")
        .ok_or("missing style slot")?;
    assert_eq!(style_slot.content, "v2");
    assert_eq!(style_slot.exposure, proto::AgentExposure::Foreground);

    let payload_file = cli_dir.join("signal_payload.json");
    tokio::fs::write(&payload_file, r#"{"source":"file"}"#).await?;
    let payload_file_str = payload_file.to_string_lossy().into_owned();
    run_cli(
        cli_dir_str,
        &[
            "signal",
            "emit",
            "cli-e2e.from-file",
            "--file",
            &payload_file_str,
            "--json",
        ],
    )
    .await?;

    let idle_bot = target
        .client
        .bots()
        .spawn(&sdk::BotSpawnRequest::new(
            "idle-watch-bot",
            "Already idle bot",
        ))
        .await?;
    tokio::time::timeout(
        Duration::from_secs(15),
        run_cli(
            cli_dir_str,
            &["bot", "watch", idle_bot.id.as_str(), "--until-idle"],
        ),
    )
    .await??;
    Ok(())
}

struct ConcurrentAskOracle {
    slow_started: Arc<tokio::sync::Notify>,
    slow_release: Arc<tokio::sync::Notify>,
    fast_done: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl Oracle for ConcurrentAskOracle {
    fn model(&self, id: &str) -> Option<ModelSpec> {
        Some(ModelSpec::fallback(id))
    }

    fn models(&self) -> Vec<ModelSpec> {
        vec![ModelSpec::fallback("default")]
    }

    async fn infer(
        &self,
        req: InferRequest<'_>,
        _blobs: &dyn BlobStore,
        _cancel: &CancelToken,
        _on_delta: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        if req.capabilities.is_empty() {
            return Ok(InferOutcome {
                turn: AssistantTurn {
                    parts: vec![Part::text(
                        r#"{"conflict_probability": 0.01, "revoked_call_ids": [], "reason": "independent"}"#,
                    )],
                    reasoning: Vec::new(),
                    calls: Vec::new(),
                },
                usage: fake_usage(req.model),
                finish_reason: FinishReason::Stop,
            });
        }
        let already_sent = req
            .context
            .items
            .last()
            .is_some_and(|item| matches!(item, EventKind::CapabilityResult { .. }));
        if already_sent {
            let (_, _, _, prompt_text) = extract_latest_user_info(&req.context.items);
            if prompt_text.contains("fast-other") {
                self.fast_done.notify_one();
            }
            return Ok(InferOutcome {
                turn: AssistantTurn {
                    parts: Vec::new(),
                    reasoning: Vec::new(),
                    calls: Vec::new(),
                },
                usage: fake_usage(req.model),
                finish_reason: FinishReason::Stop,
            });
        }

        let (target_source, _, _, prompt_text) = extract_latest_user_info(&req.context.items);
        if prompt_text.contains("ask-slow") {
            self.slow_started.notify_one();
            self.slow_release.notified().await;
            return Ok(InferOutcome {
                turn: AssistantTurn {
                    parts: Vec::new(),
                    reasoning: Vec::new(),
                    calls: vec![CapabilityCall::new(
                        "call_slow",
                        "send",
                        json!({
                            "target": target_source,
                            "text": "slow-answer",
                        }),
                    )],
                },
                usage: fake_usage(req.model),
                finish_reason: FinishReason::ToolCalls,
            });
        }

        Ok(InferOutcome {
            turn: AssistantTurn {
                parts: Vec::new(),
                reasoning: Vec::new(),
                calls: vec![CapabilityCall::new(
                    "call_fast",
                    "send",
                    json!({
                        "target": target_source,
                        "text": "fast-answer",
                    }),
                )],
            },
            usage: fake_usage(req.model),
            finish_reason: FinishReason::ToolCalls,
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_ignores_unrelated_concurrent_turn_end_and_timeline_cancel_cli_works() -> TestResult {
    let server_dir = TempDir::new("ask-conc-srv")?;
    let cli_dir = TempDir::new("ask-conc-cli")?;
    let slow_started = Arc::new(tokio::sync::Notify::new());
    let slow_release = Arc::new(tokio::sync::Notify::new());
    let fast_done = Arc::new(tokio::sync::Notify::new());

    let mut cfg = DaemonConfig::default();
    cfg.server.bind = "127.0.0.1:0".to_owned();
    cfg.storage = o_machine_server::StorageSection::InMemory {};
    cfg.oracle.discover_from_env = false;

    let daemon = ServerDaemon::start(DaemonStartOptions {
        data_dir: server_dir.0.clone(),
        config: cfg,
        startup_pairing: StartupPairingPolicy::AutoIfNoTokens,
        oracle_override: Some(Arc::new(ConcurrentAskOracle {
            slow_started: Arc::clone(&slow_started),
            slow_release: Arc::clone(&slow_release),
            fast_done: Arc::clone(&fast_done),
        })),
    })
    .await?;

    let pair_uri = daemon
        .startup_pairing()
        .ok_or("expected startup pairing ticket")?
        .uri
        .clone();
    let target_opts = TargetOptions {
        cli_dir: cli_dir.0.clone(),
        machine: None,
        endpoint: None,
        token: None,
        allow_insecure_http: false,
    };
    let _ = execute_pair_join(&target_opts, &pair_uri, Some("conc-test"), None, None).await?;
    let target = ConnectionTarget::resolve(&target_opts)?;
    let cli_dir_str = cli_dir.0.to_string_lossy().into_owned();

    // Launch slow `om ask` in background.
    let target_for_ask = ConnectionTarget::resolve(&target_opts)?;
    let ask_task = tokio::spawn(async move {
        execute_ask(
            &target_for_ask,
            &AskRequest {
                prompt: Some("ask-slow"),
                attachments: &[],
                priority: Priority::High,
                reply_to: None,
                timeout: Duration::from_secs(10),
                show_thinking_stderr: false,
                mode: ColorMode::Plain,
            },
        )
        .await
    });

    // Wait until slow trajectory is in-flight, then submit an unrelated fast turn that finishes first.
    slow_started.notified().await;
    let submit_req = proto::control::TimelineSubmitRequest {
        parts: vec![Part::text("fast-other")],
        priority: Priority::Normal,
        source_kind: Some("cron".to_owned()),
        source_id: Some(proto::SourceId::new("ext:cron")?),
        idempotency_key: None,
        reply_to: None,
        meta: serde_json::Map::new(),
    };
    let _ = target.client.timeline().submit(&submit_req).await?;
    fast_done.notified().await;
    wait_for_assistant_event(&target.client, "channel:ext:cron").await?;
    assert!(
        !ask_task.is_finished(),
        "om ask must NOT exit prematurely when an unrelated concurrent trajectory emits StreamFrame::End"
    );

    // Release slow turn -> `om ask` collects its real reply cleanly.
    slow_release.notify_one();
    let outcome = ask_task.await??;
    assert_eq!(outcome.text, "slow-answer");

    // Verify `om timeline cancel --turn-id` and `om capability list -v` CLI subcommands execute cleanly.
    run_cli(
        &cli_dir_str,
        &["timeline", "cancel", "--turn-id", "999", "--json"],
    )
    .await?;
    run_cli(&cli_dir_str, &["capability", "list", "-v"]).await?;

    daemon.shutdown().await?;
    Ok(())
}

async fn wait_for_assistant_event(client: &sdk::OMachineClient, timeline: &str) -> TestResult {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let events = client
            .timeline()
            .events_since(timeline, 0, Some(10))
            .await?
            .events;
        if events
            .iter()
            .any(|ev| matches!(ev.kind, EventKind::Assistant(_)))
        {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!("timed out waiting for assistant event on {timeline}").into());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_same_source_asks_isolate_each_turns_replies() -> TestResult {
    let server_dir = TempDir::new("ask-same-src-srv")?;
    let cli_dir = TempDir::new("ask-same-src-cli")?;
    let slow_started = Arc::new(tokio::sync::Notify::new());
    let slow_release = Arc::new(tokio::sync::Notify::new());
    let fast_done = Arc::new(tokio::sync::Notify::new());

    let mut cfg = DaemonConfig::default();
    cfg.server.bind = "127.0.0.1:0".to_owned();
    cfg.storage = o_machine_server::StorageSection::InMemory {};
    cfg.oracle.discover_from_env = false;

    let daemon = ServerDaemon::start(DaemonStartOptions {
        data_dir: server_dir.0.clone(),
        config: cfg,
        startup_pairing: StartupPairingPolicy::AutoIfNoTokens,
        oracle_override: Some(Arc::new(ConcurrentAskOracle {
            slow_started: Arc::clone(&slow_started),
            slow_release: Arc::clone(&slow_release),
            fast_done: Arc::clone(&fast_done),
        })),
    })
    .await?;

    let pair_uri = daemon
        .startup_pairing()
        .ok_or("expected startup pairing ticket")?
        .uri
        .clone();
    let target_opts = TargetOptions {
        cli_dir: cli_dir.0.clone(),
        machine: None,
        endpoint: None,
        token: None,
        allow_insecure_http: false,
    };
    let _ = execute_pair_join(&target_opts, &pair_uri, Some("same-src-test"), None, None).await?;

    let slow_target = ConnectionTarget::resolve(&target_opts)?;
    let slow_task = tokio::spawn(async move {
        execute_ask(
            &slow_target,
            &AskRequest {
                prompt: Some("ask-slow"),
                attachments: &[],
                priority: Priority::High,
                reply_to: None,
                timeout: Duration::from_secs(10),
                show_thinking_stderr: false,
                mode: ColorMode::Plain,
            },
        )
        .await
    });

    slow_started.notified().await;

    // Launch a second concurrent `om ask` on the EXACT SAME paired SourceId.
    let fast_target = ConnectionTarget::resolve(&target_opts)?;
    let fast_outcome = execute_ask(
        &fast_target,
        &AskRequest {
            prompt: Some("ask-fast"),
            attachments: &[],
            priority: Priority::High,
            reply_to: None,
            timeout: Duration::from_secs(10),
            show_thinking_stderr: false,
            mode: ColorMode::Plain,
        },
    )
    .await?;
    assert_eq!(fast_outcome.text, "fast-answer");
    assert_eq!(fast_outcome.replies.len(), 1);
    assert!(
        !slow_task.is_finished(),
        "slow same-source ask must still be waiting while fast turn overtook it"
    );

    slow_release.notify_one();
    let slow_outcome = slow_task.await??;
    assert_eq!(
        slow_outcome.text, "slow-answer",
        "slow same-source ask must NOT include fast turn's broadcast reply"
    );
    assert_eq!(slow_outcome.replies.len(), 1);

    daemon.shutdown().await?;
    Ok(())
}
