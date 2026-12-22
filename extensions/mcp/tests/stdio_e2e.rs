// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure-Rust end-to-end `stdio` MCP child-process test (`harness = false`) over live loopback
//! `WS /v1/extension`: when invoked with `--serve-mock-stdio`, acts as a real `rmcp` `stdio`
//! server that floods `> 256 KiB` to `stderr` (proving async pipe draining) and exposes an
//! `env_audit` tool (proving `env_clear()` blocks ambient provider keys while forwarding
//! allowlisted + host `SecretStore` secret env vars).

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::io::{BufRead as _, Write as _};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use gateway::{GatewayServer, ServerConfig};
use kernel::gateway::TokenPolicy;
use kernel::oracle::{FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle};
use kernel::store::{BlobStore, BotStatus, Timeline};
use kernel::telemetry::Usage;
use kernel::{Kernel, KernelConfig, SystemClock};
use om_ext_mcp::{
    GatewayMcpHostPort, MCP_CONTROL_NAMESPACE, McpControlClient as _, McpEnvSnapshot, McpManager,
    McpManagerConfig, McpPinPolicy, McpSecretUpdate, McpServerSpec, McpServerState,
    McpTransportSpec,
};
use proto::capability::{AgentExposure, CapabilityCall};
use proto::event::{AssistantTurn, EventKind, Part, Source};
use proto::wire::ExtensionRegistration;
use proto::{ExtensionId, ExtensionPermissions, SourceId, SyscallScope, UpcallKind};
use rmcp::ServerHandler;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ErrorData,
    Implementation, ListToolsResult, PaginatedRequestParams, ServerCapabilities,
    ServerConfig as McpServerConfig, Tool,
};
use rmcp::service::{RequestContext, RoleServer, serve_server};
use sdk::{CancelToken, ClientConfig, ExtensionClient, OMachineClient};
use serde_json::{Map, Value, json};
use storage::StorageBundle;
use tempfile::tempdir;
use tokio::net::TcpListener;

#[derive(Clone, Default)]
struct MockStdioServer;

impl ServerHandler for MockStdioServer {
    fn get_info(&self) -> McpServerConfig {
        McpServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_server_info(
            Implementation::new("mock-stdio-mcp", "1.0.0")
                .with_description("Mock stdio MCP server"),
        )
    }

    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = Result<ListToolsResult, ErrorData>> + Send + '_ {
        let schema: Arc<Map<String, Value>> = Arc::new(
            json!({ "type": "object", "properties": {} })
                .as_object()
                .cloned()
                .unwrap_or_default(),
        );
        std::future::ready(Ok(ListToolsResult {
            tools: vec![Tool::new("env_audit", "Audits child process env", schema)],
            ..Default::default()
        }))
    }

    fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = Result<CallToolResponse, ErrorData>> + Send + '_ {
        if request.name.as_ref() != "env_audit" {
            return std::future::ready(Err(ErrorData::invalid_params("unknown tool", None)));
        }
        let mut stderr = std::io::stderr().lock();
        for i in 0..2048_u32 {
            let _ = writeln!(stderr, "mock-stdio-stderr-line-{i:04}: {}", "x".repeat(120));
        }
        let _ = stderr.flush();

        let mut env_keys: Vec<String> = std::env::vars().map(|(k, _)| k).collect();
        env_keys.sort();
        let report = json!({
            "env_keys": env_keys,
            "python_unbuffered": std::env::var("PYTHONUNBUFFERED").ok(),
            "expanded_token": std::env::var("EXPANDED_TOKEN").ok(),
            "vault_secret": std::env::var("VAULT_SECRET").ok(),
        });
        std::future::ready(Ok(CallToolResponse::Complete(CallToolResult::success(
            vec![ContentBlock::text(report.to_string())],
        ))))
    }
}

struct ScriptedStdioOracle {
    step: AtomicUsize,
}

fn mock_usage() -> Usage {
    Usage {
        model: "mock/default".to_owned(),
        vendor: "mock".to_owned(),
        input_tokens: 10,
        cached_read_tokens: 0,
        cached_write_tokens: 0,
        output_tokens: 10,
        reasoning_tokens: 0,
        cost_usd: None,
        ttft_ms: None,
        latency_ms: 1,
    }
}

#[async_trait]
impl Oracle for ScriptedStdioOracle {
    fn model(&self, name: &str) -> Option<ModelSpec> {
        Some(ModelSpec::fallback(name))
    }

    fn models(&self) -> Vec<ModelSpec> {
        vec![ModelSpec::fallback("mock/default")]
    }

    async fn infer(
        &self,
        _req: InferRequest<'_>,
        _blobs: &dyn BlobStore,
        _cancel: &CancelToken,
        on_delta: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        let turn = self.step.fetch_add(1, Ordering::SeqCst);
        match turn {
            0 => Ok(InferOutcome {
                turn: AssistantTurn {
                    parts: Vec::new(),
                    calls: vec![CapabilityCall::new(
                        "c_env",
                        "ext_mcp_local_stdio__env_audit",
                        json!({}),
                    )],
                    reasoning: Vec::new(),
                },
                usage: mock_usage(),
                finish_reason: FinishReason::ToolCalls,
            }),
            2 => Ok(InferOutcome {
                turn: AssistantTurn {
                    parts: Vec::new(),
                    calls: vec![CapabilityCall::new(
                        "c_legacy",
                        "ext_mcp_strict_legacy__legacy_ping",
                        json!({}),
                    )],
                    reasoning: Vec::new(),
                },
                usage: mock_usage(),
                finish_reason: FinishReason::ToolCalls,
            }),
            _ => {
                on_delta(InferDelta::Text("done"));
                Ok(InferOutcome {
                    turn: AssistantTurn {
                        parts: vec![Part::text("done")],
                        calls: Vec::new(),
                        reasoning: Vec::new(),
                    },
                    usage: mock_usage(),
                    finish_reason: FinishReason::Stop,
                })
            }
        }
    }
}

async fn run_mock_stdio_server() -> Result<(), Box<dyn Error>> {
    let _ = writeln!(std::io::stderr(), "mock-stdio-boot: ready");
    let running = serve_server(MockStdioServer, rmcp::transport::io::stdio()).await?;
    let _ = running.waiting().await;
    Ok(())
}

/// Simulates a strict legacy `2025-11-25` stdio server that immediately exits (closing stdout)
/// when it receives an unknown `server/discover` request, and speaks standard `initialize`
/// (`2025-11-25`) on respawn.
fn run_strict_legacy_stdio_server() -> Result<(), Box<dyn Error>> {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let msg: Value = serde_json::from_str(trimmed)?;
        let method = msg["method"].as_str().unwrap_or_default();
        let id = msg.get("id").cloned();
        match method {
            "server/discover" => {
                // Strict legacy server exits immediately on unknown server/discover.
                return Ok(());
            }
            "initialize" => {
                let ver = msg["params"]["protocolVersion"]
                    .as_str()
                    .unwrap_or_default();
                if ver != "2025-11-25" {
                    return Err(format!(
                        "expected initialize protocolVersion 2025-11-25, got {ver}"
                    )
                    .into());
                }
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": "2025-11-25",
                        "capabilities": { "tools": {} },
                        "serverInfo": { "name": "strict-legacy-stdio", "version": "1.0.0" }
                    }
                });
                writeln!(stdout, "{resp}")?;
                stdout.flush()?;
            }
            "tools/list" => {
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "tools": [{
                            "name": "legacy_ping",
                            "description": "Strict legacy 2025-11-25 stdio ping",
                            "inputSchema": { "type": "object", "properties": {} }
                        }]
                    }
                });
                writeln!(stdout, "{resp}")?;
                stdout.flush()?;
            }
            "tools/call" => {
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": "legacy_stdio_ok" }]
                    }
                });
                writeln!(stdout, "{resp}")?;
                stdout.flush()?;
            }
            _ => {}
        }
    }
    Ok(())
}

type ConnectedExtension = (Arc<McpManager>, CancelToken, tokio::task::JoinHandle<()>);

fn connect_mcp_extension(
    endpoint: &str,
    ext_token: &str,
    workspace: std::path::PathBuf,
    env: McpEnvSnapshot,
) -> Result<ConnectedExtension, Box<dyn Error>> {
    let source = SourceId::new("ext:mcp")?;
    let om = OMachineClient::new(ClientConfig::new(endpoint, ext_token))?;
    let reg = ExtensionRegistration::new(Source::new(source.clone(), "extension"))
        .with_control_services([proto::ControlServiceSpec::new(MCP_CONTROL_NAMESPACE)
            .with_interface(proto::InterfaceContract::new(
                MCP_CONTROL_NAMESPACE,
                proto::ContractVersion::new(1, 0),
            )?)]);
    let client = ExtensionClient::connect(om.clone(), reg);
    let host_port = Arc::new(GatewayMcpHostPort::new(source, om, client.sender()));
    let mgr = Arc::new(McpManager::new(
        host_port,
        McpManagerConfig {
            workspace_dir: workspace,
            env,
            handshake_timeout_override: None,
        },
    ));
    let shutdown = CancelToken::new();
    let mgr_for_loop = Arc::clone(&mgr);
    let shutdown_for_loop = shutdown.clone();
    let task = tokio::spawn(async move {
        client.run(mgr_for_loop, shutdown_for_loop).await;
    });
    Ok((mgr, shutdown, task))
}

struct StdioTestGateway {
    kernel: Arc<Kernel>,
    bundle: StorageBundle,
    endpoint: String,
    server: GatewayServer,
    server_task: tokio::task::JoinHandle<gateway::Result<()>>,
}

async fn start_stdio_gateway(
    admin_token: &str,
    ext_token: &str,
) -> Result<StdioTestGateway, Box<dyn Error>> {
    let bundle = StorageBundle::in_memory();
    let oracle = Arc::new(ScriptedStdioOracle {
        step: AtomicUsize::new(0),
    });
    let kernel = Arc::new(Kernel::with_clock(
        KernelConfig {
            default_model: "mock/default".to_owned(),
            ..KernelConfig::default()
        },
        SystemClock::shared(),
        bundle.clone().into_kernel_deps(oracle),
    ));

    kernel
        .gateway()
        .set_memory_token(admin_token, TokenPolicy::full(SourceId::new("cli:stdio")?))?;
    kernel.gateway().set_memory_token(
        ext_token,
        TokenPolicy::extension(ExtensionPermissions {
            extension_id: ExtensionId::new("mcp")?,
            upcalls: BTreeSet::from([
                UpcallKind::Capability,
                UpcallKind::Skill,
                UpcallKind::Control,
            ]),
            syscalls: BTreeSet::from([SyscallScope::Storage, SyscallScope::Secrets]),
            hook_points: BTreeSet::new(),
            control_provide: BTreeSet::from([MCP_CONTROL_NAMESPACE.to_owned()]),
            control_call: BTreeSet::new(),
            control_call_interfaces: BTreeSet::new(),
            signal_emit: BTreeSet::new(),
            inference_models: BTreeSet::new(),
        }),
    )?;

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let server = GatewayServer::new(Arc::clone(&kernel), ServerConfig::default());
    let server_handle = server.clone();
    let server_task = tokio::spawn(async move { server_handle.serve_listener(listener).await });
    Ok(StdioTestGateway {
        kernel,
        bundle,
        endpoint,
        server,
        server_task,
    })
}

async fn wait_until<F, Fut>(
    timeout: Duration,
    label: &str,
    mut pred: F,
) -> Result<(), Box<dyn Error>>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if pred().await {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Err(format!("timed out after {timeout:?} waiting for {label}").into())
}

#[allow(clippy::too_many_lines)]
async fn run_stdio_e2e_test() -> Result<(), Box<dyn Error>> {
    let dir = tempdir()?;
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace)?;

    let admin_token = "tok_stdio_admin";
    let ext_token = "tok_stdio_ext";
    let gw = start_stdio_gateway(admin_token, ext_token).await?;
    let (kernel, bundle, endpoint, server, server_task) =
        (gw.kernel, gw.bundle, gw.endpoint, gw.server, gw.server_task);
    let admin = OMachineClient::new(ClientConfig::new(&endpoint, admin_token))?;

    let mut baseline = BTreeMap::new();
    if let Ok(path) = std::env::var("PATH") {
        baseline.insert("PATH".to_owned(), path);
    }
    let ambient_non_baseline: Vec<String> = std::env::vars()
        .map(|(k, _)| k)
        .filter(|k| {
            !matches!(
                k.as_str(),
                "PATH"
                    | "PYTHONUNBUFFERED"
                    | "EXPANDED_TOKEN"
                    | "VAULT_SECRET"
                    // macOS libSystem/CoreFoundation re-injects `__CF_USER_TEXT_ENCODING` into
                    // spawned processes on startup even after `env_clear()`.
                    | "__CF_USER_TEXT_ENCODING"
            )
        })
        .collect();
    assert!(
        !ambient_non_baseline.is_empty(),
        "parent test runner must expose ambient env vars to verify child env_clear()"
    );
    let env_snap = McpEnvSnapshot::new(
        baseline,
        BTreeMap::from([
            ("REF_VAL".to_owned(), "expanded_from_overlay".to_owned()),
            ("OPENAI_API_KEY".to_owned(), "sk_must_never_leak".to_owned()),
            ("OMACHINE_DATA_DIR".to_owned(), "/secret/data".to_owned()),
        ]),
    );
    let mcp_source = SourceId::new("ext:mcp")?;
    let (mgr, ext_shutdown, ext_task) =
        connect_mcp_extension(&endpoint, ext_token, workspace.clone(), env_snap)?;

    wait_until(
        Duration::from_secs(5),
        "initial MCP stdio extension registration",
        || async {
            kernel
                .gateway()
                .extension_session_epoch(&mcp_source)
                .is_some()
                && admin.mcp_list().await.is_ok()
        },
    )
    .await?;

    let exe = std::env::current_exe()?;
    let spec = McpServerSpec {
        name: "local_stdio".to_owned(),
        enabled: true,
        transport: McpTransportSpec::Stdio {
            command: exe.to_string_lossy().into_owned(),
            args: vec!["--serve-mock-stdio".to_owned()],
            cwd: None,
            env: BTreeMap::from([("EXPANDED_TOKEN".to_owned(), "${REF_VAL}".to_owned())]),
        },
        exposure: AgentExposure::Bot,
        claim: None,
        instructions: None,
        allow_tools: Vec::new(),
        deny_tools: Vec::new(),
        mount_skills: true,
        allow_skills: Vec::new(),
        deny_skills: Vec::new(),
        pin_policy: McpPinPolicy::Warn,
        request_timeout_secs: Some(15),
        tool_effects: BTreeMap::new(),
    };
    let mut secrets = McpSecretUpdate::default();
    secrets.secret_env = Some(BTreeMap::from([(
        "VAULT_SECRET".to_owned(),
        "vault_0600_val".to_owned(),
    )]));

    let added = admin.mcp_put(&spec, &secrets).await?;
    assert_eq!(added.server.state, McpServerState::Ready);
    assert_eq!(added.server.tools_count, 1);

    wait_until(
        Duration::from_secs(5),
        "capability ext_mcp_local_stdio__env_audit",
        || async {
            kernel
                .capabilities()
                .bot_capabilities()
                .iter()
                .any(|c| c.name == "ext_mcp_local_stdio__env_audit")
        },
    )
    .await?;

    let audit_json = execute_env_audit_bot(&admin, &bundle).await?;
    let child_env_keys: BTreeSet<String> = audit_json["env_keys"]
        .as_array()
        .ok_or("missing env_keys array")?
        .iter()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    for leaked in &ambient_non_baseline {
        assert!(
            !child_env_keys.contains(leaked),
            "ambient parent env var '{leaked}' leaked across child env_clear(): {child_env_keys:?}"
        );
    }
    assert!(
        !child_env_keys.contains("OPENAI_API_KEY"),
        "placeholder_vars OPENAI_API_KEY must never leak unless explicitly mapped"
    );
    assert!(
        !child_env_keys.contains("OMACHINE_DATA_DIR"),
        "placeholder_vars OMACHINE_DATA_DIR must never leak unless explicitly mapped"
    );
    assert_eq!(audit_json["python_unbuffered"], "1");
    assert_eq!(audit_json["expanded_token"], "expanded_from_overlay");
    assert_eq!(audit_json["vault_secret"], "vault_0600_val");

    let detail = admin.mcp_get("local_stdio").await?;
    assert!(
        !detail.stderr_tail.is_empty(),
        "expected non-empty MCP server stderr_tail"
    );
    assert!(detail.stderr_tail.len() <= om_ext_mcp::config::DEFAULT_MAX_STDERR_LINES);
    assert_eq!(detail.secret_env_keys, vec!["VAULT_SECRET".to_owned()]);

    // Verify strict legacy stdio server exiting on `server/discover` falls back cleanly via respawn
    // to `ClientLifecycleMode::Initialize` (`2025-11-25`) and executes tools end-to-end.
    let legacy_spec = McpServerSpec {
        name: "strict_legacy".to_owned(),
        enabled: true,
        transport: McpTransportSpec::Stdio {
            command: exe.to_string_lossy().into_owned(),
            args: vec!["--serve-strict-legacy-stdio".to_owned()],
            cwd: None,
            env: BTreeMap::new(),
        },
        exposure: AgentExposure::Bot,
        claim: None,
        instructions: None,
        allow_tools: Vec::new(),
        deny_tools: Vec::new(),
        mount_skills: false,
        allow_skills: Vec::new(),
        deny_skills: Vec::new(),
        pin_policy: McpPinPolicy::Off,
        request_timeout_secs: Some(15),
        tool_effects: BTreeMap::new(),
    };
    let legacy_added = admin
        .mcp_put(&legacy_spec, &McpSecretUpdate::default())
        .await?;
    assert_eq!(
        legacy_added.server.state,
        McpServerState::Ready,
        "strict legacy stdio server must succeed via respawn fallback, last_error={:?}",
        legacy_added.server.last_error
    );
    assert_eq!(legacy_added.server.tools_count, 1);
    wait_until(
        Duration::from_secs(5),
        "capability ext_mcp_strict_legacy__legacy_ping",
        || async {
            kernel
                .capabilities()
                .bot_capabilities()
                .iter()
                .any(|c| c.name == "ext_mcp_strict_legacy__legacy_ping")
        },
    )
    .await?;
    let legacy_text = execute_legacy_ping_bot(&admin, &bundle).await?;
    assert_eq!(legacy_text, "legacy_stdio_ok");
    let _ = admin.mcp_delete("strict_legacy").await?;

    // Simulate reload: shut down first extension instance, boot second instance, call recover().
    let prev_epoch = kernel.gateway().extension_session_epoch(&mcp_source);
    ext_shutdown.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(3), ext_task).await;
    mgr.shutdown().await;

    verify_stdio_recovery(
        &kernel,
        &mcp_source,
        prev_epoch,
        &endpoint,
        ext_token,
        &admin,
        workspace,
    )
    .await?;

    server.shutdown();
    let _ = tokio::time::timeout(Duration::from_secs(3), server_task).await;
    kernel.shutdown();
    Ok(())
}

async fn execute_env_audit_bot(
    admin: &OMachineClient,
    bundle: &StorageBundle,
) -> Result<Value, Box<dyn Error>> {
    let resp = admin
        .control_ok(
            "bot.spawn",
            json!({
                "name": "stdio_worker",
                "role": "auditor",
                "parts": [{ "type": "text", "text": "audit" }]
            }),
        )
        .await?;
    let bot_id = proto::BotId::new(resp["bot"]["id"].as_str().ok_or("missing id")?)?;

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut settled = false;
    while Instant::now() < deadline {
        if let Some(rec) = bundle.bots.get(&bot_id).await?
            && rec.status != BotStatus::Running
        {
            assert_eq!(rec.status, BotStatus::Idle);
            settled = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    if !settled {
        return Err(format!("timed out waiting for bot '{bot_id}' to settle").into());
    }

    let events = bundle
        .events
        .list_since(Timeline::Bot(bot_id.as_str()), 0, 50)
        .await?;
    events
        .into_iter()
        .find_map(|ev| match ev.kind {
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error,
            } if call_id == "c_env" => {
                assert!(!is_error, "env_audit failed: {parts:?}");
                parts.into_iter().find_map(|p| match p {
                    Part::Text { text } => serde_json::from_str::<Value>(&text).ok(),
                    _ => None,
                })
            }
            _ => None,
        })
        .ok_or_else(|| "missing env_audit CapabilityResult".into())
}

async fn execute_legacy_ping_bot(
    admin: &OMachineClient,
    bundle: &StorageBundle,
) -> Result<String, Box<dyn Error>> {
    let resp = admin
        .control_ok(
            "bot.spawn",
            json!({
                "name": "legacy_stdio_worker",
                "role": "tester",
                "parts": [{ "type": "text", "text": "ping" }]
            }),
        )
        .await?;
    let bot_id = proto::BotId::new(resp["bot"]["id"].as_str().ok_or("missing id")?)?;

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut settled = false;
    while Instant::now() < deadline {
        if let Some(rec) = bundle.bots.get(&bot_id).await?
            && rec.status != BotStatus::Running
        {
            assert_eq!(rec.status, BotStatus::Idle);
            settled = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    if !settled {
        return Err(format!("timed out waiting for bot '{bot_id}' to settle").into());
    }

    let events = bundle
        .events
        .list_since(Timeline::Bot(bot_id.as_str()), 0, 50)
        .await?;
    events
        .into_iter()
        .find_map(|ev| match ev.kind {
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error,
            } if call_id == "c_legacy" => {
                assert!(!is_error, "legacy_ping failed: {parts:?}");
                parts.into_iter().find_map(|p| match p {
                    Part::Text { text } => Some(text),
                    _ => None,
                })
            }
            _ => None,
        })
        .ok_or_else(|| "missing legacy_ping CapabilityResult".into())
}

async fn verify_stdio_recovery(
    kernel: &Kernel,
    mcp_source: &SourceId,
    prev_epoch: Option<u64>,
    endpoint: &str,
    ext_token: &str,
    admin: &OMachineClient,
    workspace: std::path::PathBuf,
) -> Result<(), Box<dyn Error>> {
    let (mgr2, shutdown2, task2) = connect_mcp_extension(
        endpoint,
        ext_token,
        workspace,
        McpEnvSnapshot::new(
            BTreeMap::new(),
            BTreeMap::from([("REF_VAL".to_owned(), "expanded_from_overlay".to_owned())]),
        ),
    )?;
    wait_until(
        Duration::from_secs(5),
        "reconnected MCP stdio extension registration",
        || async {
            let epoch = kernel.gateway().extension_session_epoch(mcp_source);
            epoch.is_some() && epoch != prev_epoch && admin.mcp_list().await.is_ok()
        },
    )
    .await?;
    assert_eq!(mgr2.recover().await?, 1);
    wait_until(
        Duration::from_secs(5),
        "recovered local_stdio Ready state",
        || async {
            admin
                .mcp_get("local_stdio")
                .await
                .is_ok_and(|detail| detail.summary.state == McpServerState::Ready)
        },
    )
    .await?;
    assert_eq!(
        admin.mcp_get("local_stdio").await?.summary.state,
        McpServerState::Ready
    );
    shutdown2.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(3), task2).await;
    mgr2.shutdown().await;
    Ok(())
}

fn main() -> ExitCode {
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("failed to build tokio runtime: {err}");
            return ExitCode::FAILURE;
        }
    };

    let res = if std::env::args().any(|a| a == "--serve-mock-stdio") {
        rt.block_on(run_mock_stdio_server())
    } else if std::env::args().any(|a| a == "--serve-strict-legacy-stdio") {
        run_strict_legacy_stdio_server()
    } else {
        rt.block_on(run_stdio_e2e_test())
    };
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("stdio_e2e failed: {err}");
            ExitCode::FAILURE
        }
    }
}
