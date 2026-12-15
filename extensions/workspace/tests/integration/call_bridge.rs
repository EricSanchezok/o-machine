// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Tier A end-to-end integration tests verifying the full `om-call` multicall CLI, loopback
//! bridge, `--blob-file` / `--save-blobs`, default-on `notify_on_exit` + `om-call notify`,
//! per-process token revocation, rate limiting, workspace confinement, and real OS sandbox
//! execution (`SandboxMode::Auto`).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use kernel::capability::{Capability, CapabilityGroupMeta, InvokeContext};
use kernel::store::Timeline;
use om_ext_workspace::DEFAULT_WORKSPACE_GROUP;
use proto::capability::{
    AgentExposure, CapabilityEffect, CapabilitySpec, InvocationSurface,
    encode_remote_capability_name,
};
use proto::event::{BlobData, EventKind, Part};
use proto::{BlobId, CapabilityOutput, InterfaceContract, InterfaceRequirement, SourceId, Value};
use serde_json::json;
use storage::StorageBundle;
use tempfile::tempdir;

use crate::{BotToolDriver, ScriptedOracle, SidecarE2eHarness, TINY_PNG, TestResult};

struct MockQueryCap {
    spec: CapabilitySpec,
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl Capability for MockQueryCap {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, args: Value, _ctx: InvokeContext) -> kernel::Result<CapabilityOutput> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let idx = args.get("index").and_then(Value::as_i64).unwrap_or(0);
        let fmt = args
            .get("format")
            .and_then(Value::as_str)
            .unwrap_or("summary");
        Ok(CapabilityOutput::text(
            json!({
                "index": idx,
                "format": fmt,
                "heights": [[64 + idx, 65 + idx], [64 + idx, 66 + idx]]
            })
            .to_string(),
        ))
    }
}

struct MockDesignCap {
    spec: CapabilitySpec,
}

#[async_trait]
impl Capability for MockDesignCap {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, args: Value, ctx: InvokeContext) -> kernel::Result<CapabilityOutput> {
        let name = args
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("unnamed");
        let blob_id_str = args
            .get("blueprint_blob")
            .and_then(Value::as_str)
            .ok_or_else(|| kernel::KernelError::InvalidArgument("missing blueprint_blob".into()))?;
        let blob_id = BlobId::new(blob_id_str)?;
        let raw = ctx.blobs.get(&blob_id).await?;
        let parsed: Value = serde_json::from_slice(&raw.bytes)
            .map_err(|e| kernel::KernelError::InvalidArgument(format!("bad json: {e}")))?;
        let blocks = parsed
            .get("blocks")
            .and_then(Value::as_u64)
            .unwrap_or_default();

        let preview_id = ctx
            .blobs
            .put(BlobData::new(
                "image/png",
                Some("preview.png".to_owned()),
                Bytes::from_static(TINY_PNG),
            ))
            .await?;

        Ok(CapabilityOutput {
            parts: vec![
                Part::text(json!({ "status": "ok", "name": name, "blocks": blocks }).to_string()),
                Part::blob(preview_id, "image/png", Some("preview.png".to_owned())),
            ],
            is_error: false,
        })
    }
}

fn register_mock_craft_group(kernel: &kernel::Kernel, query_calls: Arc<AtomicUsize>) -> TestResult {
    let ws_req = InterfaceRequirement {
        interface: InterfaceContract::parse("workspace@1.0")?,
        operations: vec!["exec".to_owned()],
    };
    kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "craft_tools".to_owned(),
            exposure: AgentExposure::Bot,
            interface: Some(InterfaceContract::parse("craft@1.0")?),
            requires: vec![ws_req],
            claim: Some("Mock craft tools requiring workspace".to_owned()),
            instructions: Some("Use craft query directly and craft design via om-call.".to_owned()),
        },
        vec![
            Arc::new(MockQueryCap {
                spec: CapabilitySpec::new(
                    "query",
                    "Query structured grid data",
                    json!({
                        "type": "object",
                        "required": ["index"],
                        "properties": {
                            "index": { "type": "integer", "description": "Sample index" },
                            "format": { "type": "string", "enum": ["summary", "grid"] }
                        },
                        "additionalProperties": false
                    }),
                )
                .with_effect(CapabilityEffect::read_only(Vec::new())),
                calls: query_calls,
            }),
            Arc::new(MockDesignCap {
                spec: CapabilitySpec::new(
                    "design",
                    "Validate blueprint JSON blob and render PNG preview",
                    json!({
                        "type": "object",
                        "required": ["name", "blueprint_blob"],
                        "properties": {
                            "name": { "type": "string", "description": "Structure name" },
                            "blueprint_blob": { "type": "string", "description": "Uploaded JSON blob ID" }
                        },
                        "additionalProperties": false
                    }),
                )
                .with_surface(InvocationSurface::CliOnly),
            }),
        ],
    )?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn om_call_e2e_pipeline_blob_transfer_help_and_zero_tape_pollution() -> TestResult {
    let tmp = tempdir()?;
    let bundle = StorageBundle::in_memory();
    let oracle = Arc::new(ScriptedOracle::new(Vec::new()));
    let h = SidecarE2eHarness::start(
        tmp.path(),
        Arc::clone(&oracle) as Arc<dyn kernel::oracle::Oracle>,
        bundle.clone(),
    )
    .await?;

    let query_calls = Arc::new(AtomicUsize::new(0));
    register_mock_craft_group(&h.kernel, Arc::clone(&query_calls))?;

    let ext_source = SourceId::new("ext:workspace")?;
    let exec_cap = encode_remote_capability_name(&ext_source, DEFAULT_WORKSPACE_GROUP, "exec");
    let bot =
        BotToolDriver::spawn(Arc::clone(&h.kernel), bundle.clone(), Arc::clone(&oracle)).await?;

    // Single `exec` command runs inside the active OS sandbox (`SandboxMode::Auto`), exercises
    // `om-call list`, `--help`, looped `om-call craft query`, `--blob-file` upload, and
    // `--save-blobs` download without writing a single intermediate event to Timeline::Bot!
    let script = r#"
set -e
LIST_OUT=$(om-call list)
echo "$LIST_OUT" | grep -q "craft query"
echo "$LIST_OUT" | grep -q "craft design"
if echo "$LIST_OUT" | grep -q "workspace exec"; then
  echo "UNEXPECTED_WS_EXEC" >&2
  exit 2
fi
HELP_OUT=$(om-call craft design --help)
echo "$HELP_OUT" | grep -q -- "--blueprint-blob"
echo "$HELP_OUT" | grep -q -- "--blob-file"
echo "$HELP_OUT" | grep -q -- "--schema"
SCHEMA_OUT=$(om-call craft design --schema)
echo "$SCHEMA_OUT" | grep -q '"blueprint_blob"'

mkdir -p subdir
cd subdir
python3 - <<'PY'
import json, subprocess

total = 0
for i in range(3):
    raw = subprocess.check_output(
        ["om-call", "craft", "query", "--index", str(i), "--format", "grid"],
        text=True,
    )
    doc = json.loads(raw)
    assert doc["format"] == "grid", doc
    total += doc["heights"][0][0]

with open("plan.json", "w") as f:
    json.dump({"blocks": total}, f)

out = subprocess.check_output(
    [
        "om-call", "craft", "design",
        "--name", "oak-cabin",
        "--blob-file", "blueprint_blob=./plan.json",
        "--save-blobs", "./previews",
    ],
    text=True,
)
print("DESIGN_OUT=" + out.strip())
PY
test -s ./previews/preview.png
echo "PIPELINE_OK"
"#;

    let before_events = h
        .bundle
        .events
        .list_since(Timeline::Bot(&bot.bot_id), 0, 100)
        .await?
        .len();
    let output = bot.call_text(&exec_cap, json!({ "cmd": script })).await?;
    assert!(
        output.contains("PIPELINE_OK") && output.contains("\"blocks\":195"),
        "expected full pipeline success with blocks=195 (64+65+66), got: {output}"
    );
    assert!(
        output.contains("path=subdir/previews/preview.png"),
        "expected saved preview path resolved relative to subdir cwd in om-call stdout, got: {output}"
    );
    assert_eq!(
        query_calls.load(Ordering::Relaxed),
        3,
        "expected exactly 3 craft query calls from Python loop"
    );

    // Verify Timeline::Bot contains ZERO craft_tools__* CapabilityCall events (only the 1 exec!).
    let events = h
        .bundle
        .events
        .list_since(Timeline::Bot(&bot.bot_id), 0, 100)
        .await?;
    assert!(events.len() > before_events);
    let craft_tape_calls = events
        .iter()
        .filter(|ev| match &ev.kind {
            EventKind::Assistant(turn) => turn
                .calls
                .iter()
                .any(|c| c.name.starts_with("craft_tools__")),
            _ => false,
        })
        .count();
    assert_eq!(
        craft_tape_calls, 0,
        "om-call invocations must never pollute Timeline::Bot"
    );

    // Verify saved PNG bytes on disk match TINY_PNG verbatim under subdir/previews/.
    let saved_png = std::fs::read(tmp.path().join("default_ws/subdir/previews/preview.png"))?;
    assert_eq!(saved_png.as_slice(), TINY_PNG);

    h.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn om_call_background_notify_and_default_notify_on_exit_wake_bot() -> TestResult {
    let tmp = tempdir()?;
    let bundle = StorageBundle::in_memory();
    let oracle = Arc::new(ScriptedOracle::new(Vec::new()));
    let h = SidecarE2eHarness::start(
        tmp.path(),
        Arc::clone(&oracle) as Arc<dyn kernel::oracle::Oracle>,
        bundle.clone(),
    )
    .await?;

    let ext_source = SourceId::new("ext:workspace")?;
    let exec_cap = encode_remote_capability_name(&ext_source, DEFAULT_WORKSPACE_GROUP, "exec");
    let bot =
        BotToolDriver::spawn(Arc::clone(&h.kernel), bundle.clone(), Arc::clone(&oracle)).await?;

    let bg_cmd = r#"
om-call notify "milestone 1 reached"
sleep 0.25
echo "FINAL_WATCHER_RESULT=42"
"#;
    let res = bot
        .call_text(&exec_cap, json!({ "cmd": bg_cmd, "background": true }))
        .await?;
    assert!(
        res.contains("state=running"),
        "expected background running response, got: {res}"
    );

    // Wait up to 5s for both the interim `om-call notify` AND the `notify_on_exit` wakeup to
    // land on Timeline::Bot.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut saw_interim = false;
    let mut saw_exit = false;
    while tokio::time::Instant::now() < deadline {
        let events = h
            .bundle
            .events
            .list_since(Timeline::Bot(&bot.bot_id), 0, 200)
            .await?;
        for ev in &events {
            if let EventKind::User { parts } = &ev.kind {
                let text: String = parts
                    .iter()
                    .filter_map(Part::as_text)
                    .collect::<Vec<_>>()
                    .join("\n");
                if text.contains("milestone 1 reached") {
                    saw_interim = true;
                }
                if text.contains("exited]") && text.contains("FINAL_WATCHER_RESULT=42") {
                    saw_exit = true;
                }
            }
        }
        if saw_interim && saw_exit {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(saw_interim, "expected Bot wakeup from `om-call notify`");
    assert!(
        saw_exit,
        "expected Bot wakeup from default-on `notify_on_exit` with output tail"
    );

    // Verify `notify_on_exit: false` suppresses the exit wakeup cleanly.
    let before_muted = h
        .bundle
        .events
        .list_since(Timeline::Bot(&bot.bot_id), 0, 200)
        .await?
        .len();
    let _ = bot
        .call_text(
            &exec_cap,
            json!({
                "cmd": "sleep 0.1; echo MUTED_BG_DONE",
                "background": true,
                "notify_on_exit": false
            }),
        )
        .await?;
    tokio::time::sleep(Duration::from_millis(350)).await;
    let after_muted_events = h
        .bundle
        .events
        .list_since(Timeline::Bot(&bot.bot_id), 0, 200)
        .await?;
    let saw_muted_wakeup = after_muted_events
        .iter()
        .skip(before_muted)
        .any(|ev| match &ev.kind {
            EventKind::User { parts } => parts
                .iter()
                .filter_map(Part::as_text)
                .any(|t| t.contains("MUTED_BG_DONE")),
            _ => false,
        });
    assert!(
        !saw_muted_wakeup,
        "notify_on_exit=false must suppress exit wakeup"
    );

    h.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn om_call_security_revokes_token_on_exit_blocks_escapes_and_rate_limits() -> TestResult {
    let tmp = tempdir()?;
    let bundle = StorageBundle::in_memory();
    let oracle = Arc::new(ScriptedOracle::new(Vec::new()));
    let h = SidecarE2eHarness::start(
        tmp.path(),
        Arc::clone(&oracle) as Arc<dyn kernel::oracle::Oracle>,
        bundle.clone(),
    )
    .await?;

    let query_calls = Arc::new(AtomicUsize::new(0));
    register_mock_craft_group(&h.kernel, Arc::clone(&query_calls))?;

    let ext_source = SourceId::new("ext:workspace")?;
    let exec_cap = encode_remote_capability_name(&ext_source, DEFAULT_WORKSPACE_GROUP, "exec");
    let bot =
        BotToolDriver::spawn(Arc::clone(&h.kernel), bundle.clone(), Arc::clone(&oracle)).await?;

    // 1. Capture child's ephemeral OMACHINE_CALL_URL & OMACHINE_CALL_TOKEN and verify they are
    //    revoked immediately once the process exits.
    let leak_res = bot
        .call_text(
            &exec_cap,
            json!({ "cmd": "printf '%s|%s\n' \"$OMACHINE_CALL_URL\" \"$OMACHINE_CALL_TOKEN\"" }),
        )
        .await?;
    let line = leak_res
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("http://127.0.0.1:"))
        .ok_or_else(|| format!("missing url|token line in exec output: {leak_res}"))?;
    let (bridge_url, stale_token) = line.split_once('|').ok_or("missing url|token separator")?;
    assert!(bridge_url.starts_with("http://127.0.0.1:"));
    assert_eq!(stale_token.len(), 64, "expected 256-bit hex token");

    // Reusing the exited process's token MUST fail with 401 unauthorized!
    let http = reqwest::Client::new();
    let stale_resp = http
        .get(format!("{bridge_url}/v1/list"))
        .bearer_auth(stale_token)
        .send()
        .await?;
    assert_eq!(
        stale_resp.status().as_u16(),
        401,
        "stale token from exited exec child must be immediately revoked"
    );

    // 2. Verify invalid flag, path traversal in `--blob-file`, recursive workspace exec, and
    //    `om-call notify` burst rate limiting all fail cleanly with exit code 1 and `[code]`.
    let guard_script = r#"
set +e
ERR_FLAG=$(om-call craft query --bogus-flag 1 2>&1)
RC_FLAG=$?
ERR_ESC=$(om-call craft design --name x --blob-file blueprint_blob=../../../etc/hosts 2>&1)
RC_ESC=$?
ERR_NEST=$(om-call ext_workspace_ws__exec --cmd "echo hi" 2>&1)
RC_NEST=$?

# Burst 5 rapid notifies (bucket capacity = 3 -> 4th/5th must hit [rate_limited]).
RATE_HIT=0
for i in 1 2 3 4 5; do
  OUT=$(om-call notify "ping $i" 2>&1)
  if echo "$OUT" | grep -q "rate_limited"; then
    RATE_HIT=1
  fi
done

echo "RC_FLAG=$RC_FLAG ERR_FLAG=$ERR_FLAG"
echo "RC_ESC=$RC_ESC ERR_ESC=$ERR_ESC"
echo "RC_NEST=$RC_NEST ERR_NEST=$ERR_NEST"
echo "RATE_HIT=$RATE_HIT"
"#;
    let guard_out = bot
        .call_text(&exec_cap, json!({ "cmd": guard_script }))
        .await?;
    assert!(
        guard_out.contains("RC_FLAG=1") && guard_out.contains("[invalid_arguments]"),
        "expected RC_FLAG=1 with [invalid_arguments]: {guard_out}"
    );
    assert!(
        guard_out.contains("RC_ESC=1"),
        "expected path traversal in --blob-file to fail with exit 1: {guard_out}"
    );
    assert!(
        guard_out.contains("RC_NEST=1"),
        "expected nested workspace exec via om-call to fail with exit 1: {guard_out}"
    );
    assert!(
        guard_out.contains("RATE_HIT=1"),
        "expected rapid notify burst to trigger [rate_limited]: {guard_out}"
    );

    h.shutdown().await;
    Ok(())
}
