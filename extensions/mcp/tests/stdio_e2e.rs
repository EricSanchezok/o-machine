// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure-Rust end-to-end `stdio` MCP child-process test (`harness = false`):
//! when invoked with `--serve-mock-stdio`, acts as a real `rmcp` `stdio` server that floods
//! `> 256 KiB` to `stderr` (proving async pipe draining) and exposes an `env_audit` tool (proving
//! `env_clear()` blocks ambient provider keys while forwarding allowlisted + `0600` secret env).

use std::collections::BTreeMap;
use std::error::Error;
use std::io::Write as _;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use kernel::oracle::{FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle};
use kernel::store::{BlobStore, BotStatus, Timeline};
use kernel::telemetry::Usage;
use kernel::{CancelToken, Clock, Kernel, KernelConfig, SystemClock};
use mcp::{
    McpEnvSnapshot, McpManager, McpManagerConfig, McpPinPolicy, McpSecretUpdate, McpServerSpec,
    McpServerState, McpTransportSpec,
};
use proto::capability::{CapabilityCall, CapabilityExposure};
use proto::event::{AssistantTurn, EventKind, Part};
use rmcp::ServerHandler;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ErrorData,
    Implementation, ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig,
    Tool,
};
use rmcp::service::{RequestContext, RoleServer, serve_server};
use serde_json::{Map, Value, json};
use storage::StorageBundle;
use tempfile::tempdir;

#[derive(Clone, Default)]
struct MockStdioServer;

impl ServerHandler for MockStdioServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_server_info(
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
        // Flood > 256 KiB of stderr noise to verify parent async stderr drain never deadlocks.
        let mut stderr = std::io::stderr().lock();
        for i in 0..2048_u32 {
            let _ = writeln!(stderr, "mock-stdio-stderr-line-{i:04}: {}", "x".repeat(120));
        }
        let _ = stderr.flush();

        let report = json!({
            "has_openai": std::env::var("OPENAI_API_KEY").is_ok(),
            "has_omachine": std::env::var("OMACHINE_DATA_DIR").is_ok(),
            "python_unbuffered": std::env::var("PYTHONUNBUFFERED").ok(),
            "expanded_token": std::env::var("EXPANDED_TOKEN").ok(),
            "vault_secret": std::env::var("VAULT_SECRET").ok(),
        });
        std::future::ready(Ok(CallToolResponse::Complete(CallToolResult::success(
            vec![ContentBlock::text(report.to_string())],
        ))))
    }
}

struct SingleCallOracle {
    called: std::sync::atomic::AtomicBool,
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
impl Oracle for SingleCallOracle {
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
        if self.called.swap(true, std::sync::atomic::Ordering::SeqCst) {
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
        } else {
            Ok(InferOutcome {
                turn: AssistantTurn {
                    parts: Vec::new(),
                    calls: vec![CapabilityCall {
                        call_id: "c_env".to_owned(),
                        name: "local_stdio__env_audit".to_owned(),
                        args: json!({}),
                    }],
                    reasoning: Vec::new(),
                },
                usage: mock_usage(),
                finish_reason: FinishReason::ToolCalls,
            })
        }
    }
}

async fn run_mock_stdio_server() -> Result<(), Box<dyn Error>> {
    let _ = writeln!(std::io::stderr(), "mock-stdio-boot: ready");
    let running = serve_server(MockStdioServer, rmcp::transport::io::stdio()).await?;
    let _ = running.waiting().await;
    Ok(())
}

async fn run_stdio_e2e_test() -> Result<(), Box<dyn Error>> {
    let dir = tempdir()?;
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace)?;

    let bundle = StorageBundle::in_memory();
    let oracle = Arc::new(SingleCallOracle {
        called: std::sync::atomic::AtomicBool::new(false),
    });
    let kernel = Arc::new(Kernel::with_clock(
        KernelConfig {
            default_model: "mock/default".to_owned(),
            ..KernelConfig::default()
        },
        SystemClock::shared(),
        bundle.clone().into_kernel_deps(oracle, Vec::new()),
    ));

    // Only safe PATH in baseline; placeholder overlay carries `REF_VAL` (not inherited unless referenced).
    let mut baseline = BTreeMap::new();
    if let Ok(path) = std::env::var("PATH") {
        baseline.insert("PATH".to_owned(), path);
    }
    let env_snap = McpEnvSnapshot::new(
        baseline,
        BTreeMap::from([
            ("REF_VAL".to_owned(), "expanded_from_overlay".to_owned()),
            ("OPENAI_API_KEY".to_owned(), "sk_must_never_leak".to_owned()),
        ]),
    );
    let mgr = Arc::new(McpManager::new(
        Arc::clone(kernel.capabilities()),
        Arc::clone(&bundle.state),
        SystemClock::shared() as Arc<dyn Clock>,
        McpManagerConfig {
            mcp_dir: dir.path().join("mcp"),
            workspace_dir: workspace,
            env: env_snap,
        },
    )?);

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
        exposure: CapabilityExposure::Bot,
        claim: None,
        instructions: None,
        allow_tools: Vec::new(),
        deny_tools: Vec::new(),
        pin_policy: McpPinPolicy::Warn,
        request_timeout_secs: Some(15),
    };
    let secrets = McpSecretUpdate {
        secret_env: Some(BTreeMap::from([(
            "VAULT_SECRET".to_owned(),
            "vault_0600_val".to_owned(),
        )])),
        ..McpSecretUpdate::default()
    };

    let added = mgr.put_server(spec, &secrets).await?;
    assert_eq!(added.server.state, McpServerState::Ready);
    assert_eq!(added.server.tools_count, 1);

    let audit_json = execute_env_audit_bot(&kernel, &bundle).await?;
    assert_eq!(
        audit_json["has_openai"], false,
        "OPENAI_API_KEY must never leak"
    );
    assert_eq!(
        audit_json["has_omachine"], false,
        "OMACHINE_* must never leak"
    );
    assert_eq!(audit_json["python_unbuffered"], "1");
    assert_eq!(audit_json["expanded_token"], "expanded_from_overlay");
    assert_eq!(audit_json["vault_secret"], "vault_0600_val");

    let detail = mgr.get_server("local_stdio")?;
    assert!(!detail.stderr_tail.is_empty());
    assert!(detail.stderr_tail.len() <= 32);
    assert_eq!(detail.secret_env_keys, vec!["VAULT_SECRET".to_owned()]);

    verify_stdio_recovery(&kernel, &bundle, dir.path(), &mgr).await?;
    kernel.shutdown();
    Ok(())
}

async fn execute_env_audit_bot(
    kernel: &Kernel,
    bundle: &StorageBundle,
) -> Result<Value, Box<dyn Error>> {
    let token = "tok_stdio_test";
    kernel
        .gateway()
        .put_token(
            "tok_stdio",
            token,
            kernel::gateway::TokenPolicy::full(proto::SourceId::new("cli:stdio")?),
        )
        .await?;
    let resp = kernel
        .gateway()
        .handle_control(
            token,
            proto::wire::ControlRequest {
                op: "bot.spawn".to_owned(),
                payload: json!({
                    "name": "stdio_worker",
                    "role": "auditor",
                    "parts": [{ "type": "text", "text": "audit" }]
                }),
            },
        )
        .await;
    assert!(resp.ok, "bot.spawn failed: {}", resp.payload);
    let bot_id = proto::BotId::new(resp.payload["bot"]["id"].as_str().ok_or("missing id")?)?;

    for _ in 0..200 {
        if let Some(rec) = bundle.bots.get(&bot_id).await?
            && rec.status != BotStatus::Running
        {
            assert_eq!(rec.status, BotStatus::Idle);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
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

async fn verify_stdio_recovery(
    kernel: &Kernel,
    bundle: &StorageBundle,
    root: &std::path::Path,
    mgr: &McpManager,
) -> Result<(), Box<dyn Error>> {
    mgr.shutdown().await;
    let mgr2 = Arc::new(McpManager::new(
        Arc::clone(kernel.capabilities()),
        Arc::clone(&bundle.state),
        SystemClock::shared() as Arc<dyn Clock>,
        McpManagerConfig {
            mcp_dir: root.join("mcp"),
            workspace_dir: root.join("workspace"),
            env: McpEnvSnapshot::new(
                BTreeMap::new(),
                BTreeMap::from([("REF_VAL".to_owned(), "expanded_from_overlay".to_owned())]),
            ),
        },
    )?);
    assert_eq!(mgr2.recover().await?, 1);
    for _ in 0..100 {
        if mgr2.get_server("local_stdio")?.summary.state == McpServerState::Ready {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        mgr2.get_server("local_stdio")?.summary.state,
        McpServerState::Ready
    );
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
