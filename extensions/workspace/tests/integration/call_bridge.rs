// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Tier A end-to-end integration tests verifying the full `om-call` multicall CLI, per-process
//! `0600` UDS bridge (Unix) / auth-first TCP bridge (Windows), `-o json`, `--blob-file` /
//! `--save-blobs`, default-on `notify_on_exit` + `om-call notify`, `proc(wait_ms)` exit dedup,
//! immediate session revocation on exit and kill, rate limiting, workspace confinement, and real
//! OS sandbox execution (`SandboxMode::Auto`).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use kernel::capability::{Capability, CapabilityGroupMeta, InvokeContext};
use kernel::store::Timeline;
use om_ext_workspace::{
    DEFAULT_WORKSPACE_GROUP, ProcessState, WorkspaceControlClient, WorkspaceProcGetRequest,
};
use proto::capability::{
    AgentExposure, CapabilityEffect, CapabilitySpec, InvocationSurface,
    encode_remote_capability_name,
};
use proto::event::{BlobData, EventKind, Part};
use proto::{BlobId, CapabilityOutput, InterfaceContract, InterfaceRequirement, SourceId, Value};
use serde_json::json;
use storage::StorageBundle;
use tempfile::tempdir;

use crate::{BotToolDriver, ScriptedOracle, SidecarE2eHarness, TINY_PNG, TestResult, wait_until};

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
GROUP_OUT=$(om-call craft)
echo "$GROUP_OUT" | grep -q "craft query"
echo "$GROUP_OUT" | grep -q "craft design"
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
        ["om-call", "-o", "json", "craft", "query", "--index", str(i), "--format", "grid"],
        text=True,
    )
    env = json.loads(raw)
    assert env["ok"] is True, env
    assert env["data"]["format"] == "grid", env
    total += env["data"]["heights"][0][0]

with open("plan.json", "w") as f:
    json.dump({"blocks": total}, f)

out = subprocess.check_output(
    [
        "om-call", "craft", "design",
        "--name", "oak-cabin",
        "--blob-file", "blueprint_blob=./plan.json",
        "--save-blobs", "./previews",
        "-o", "json",
    ],
    text=True,
)
env = json.loads(out)
assert env["ok"] is True, env
assert env["data"]["blocks"] == 195, env
assert len(env["blobs"]) == 1, env
assert env["blobs"][0]["saved_path"] == "subdir/previews/preview.png", env
print("DESIGN_OUT=" + json.dumps(env))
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
        output.contains("PIPELINE_OK") && output.contains("\"blocks\": 195"),
        "expected full pipeline success with blocks=195 (64+65+66), got: {output}"
    );
    assert!(
        output.contains("subdir/previews/preview.png"),
        "expected saved preview path resolved relative to subdir cwd in om-call JSON stdout, got: {output}"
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
#[allow(clippy::too_many_lines)]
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
    let ws_ctrl = WorkspaceControlClient::default_namespace(&h.admin);
    let bot =
        BotToolDriver::spawn(Arc::clone(&h.kernel), bundle.clone(), Arc::clone(&oracle)).await?;

    let bg_cmd = r#"
om-call notify "milestone 1 reached"
echo "FINAL_WATCHER_RESULT=42"
"#;
    let res = bot
        .call_text(&exec_cap, json!({ "cmd": bg_cmd, "background": true }))
        .await?;
    assert!(
        res.contains("state=running"),
        "expected background running response, got: {res}"
    );

    // Wait for both the interim `om-call notify` AND the `notify_on_exit` wakeup on Timeline::Bot.
    if let Err(err) = wait_until(
        Duration::from_secs(10),
        "om-call notify and default notify_on_exit wakeups",
        || async {
            let events = h
                .bundle
                .events
                .list_since(Timeline::Bot(&bot.bot_id), 0, 400)
                .await?;
            let mut saw_interim = false;
            let mut saw_exit = false;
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
            Ok((saw_interim && saw_exit).then_some(()))
        },
    )
    .await
    {
        let events = h
            .bundle
            .events
            .list_since(Timeline::Bot(&bot.bot_id), 0, 400)
            .await?;
        let user_texts: Vec<String> = events
            .iter()
            .filter_map(|ev| match &ev.kind {
                EventKind::User { parts } => Some(
                    parts
                        .iter()
                        .filter_map(Part::as_text)
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
                _ => None,
            })
            .collect();
        return Err(format!("{err}; initial_res={res:?}; user_events={user_texts:?}").into());
    }

    // Verify `notify_on_exit: false` suppresses the exit wakeup cleanly:
    // wait until the muted process exits, then wait for a follow-up sentinel exit wakeup.
    let before_muted = h
        .bundle
        .events
        .list_since(Timeline::Bot(&bot.bot_id), 0, 400)
        .await?
        .len();
    let muted = bot
        .call_text(
            &exec_cap,
            json!({
                "cmd": "echo MUTED_BG_DONE",
                "background": true,
                "notify_on_exit": false
            }),
        )
        .await?;
    let muted_proc_id = muted
        .split_whitespace()
        .find_map(|tok| tok.strip_prefix("proc_id="))
        .ok_or_else(|| format!("missing proc_id in {muted}"))?
        .to_owned();
    wait_until(
        Duration::from_secs(10),
        "muted background process exit",
        || async {
            let detail = ws_ctrl
                .proc_get(&WorkspaceProcGetRequest {
                    proc_id: muted_proc_id.clone(),
                    tail_bytes: Some(0),
                })
                .await?;
            Ok((detail.summary.state == ProcessState::Exited).then_some(()))
        },
    )
    .await?;
    let _ = bot
        .call_text(
            &exec_cap,
            json!({
                "cmd": "echo SENTINEL_EXIT_WAKE",
                "background": true
            }),
        )
        .await?;
    let after_muted_events = wait_until(
        Duration::from_secs(10),
        "sentinel notify_on_exit wakeup after muted process",
        || async {
            let events = h
                .bundle
                .events
                .list_since(Timeline::Bot(&bot.bot_id), 0, 400)
                .await?;
            let saw_sentinel = events.iter().skip(before_muted).any(|ev| match &ev.kind {
                EventKind::User { parts } => parts
                    .iter()
                    .filter_map(Part::as_text)
                    .any(|t| t.contains("SENTINEL_EXIT_WAKE")),
                _ => false,
            });
            Ok(saw_sentinel.then_some(events))
        },
    )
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

    // Verify `proc(id, wait_ms=...)` observing background exit suppresses duplicate exit wakeup.
    // Gate child exit on stdin (`read _`) released from within `proc(input, eof, wait_ms)` so
    // `ProcWaiterGuard` is guaranteed active before the child can exit.
    let proc_cap = encode_remote_capability_name(&ext_source, DEFAULT_WORKSPACE_GROUP, "proc");
    let before_proc_wait = h
        .bundle
        .events
        .list_since(Timeline::Bot(&bot.bot_id), 0, 400)
        .await?
        .len();
    let started = bot
        .call_text(
            &exec_cap,
            json!({
                "cmd": "read _",
                "background": true,
                "interactive": true
            }),
        )
        .await?;
    let proc_id = started
        .split_whitespace()
        .find_map(|tok| tok.strip_prefix("proc_id="))
        .ok_or_else(|| format!("missing proc_id in {started}"))?
        .to_owned();
    let waited = bot
        .call_text(
            &proc_cap,
            json!({
                "id": &proc_id,
                "input": "go\n",
                "eof": true,
                "wait_ms": 5000
            }),
        )
        .await?;
    assert!(
        waited.contains("state=exited"),
        "expected proc(wait_ms) to observe exit directly, got: {waited}"
    );
    let _ = bot
        .call_text(
            &exec_cap,
            json!({
                "cmd": "echo SENTINEL_DEDUP_WAKE",
                "background": true
            }),
        )
        .await?;
    let after_proc_wait = wait_until(
        Duration::from_secs(10),
        "sentinel exit wakeup after proc(wait_ms) dedup",
        || async {
            let events = h
                .bundle
                .events
                .list_since(Timeline::Bot(&bot.bot_id), 0, 400)
                .await?;
            let saw_sentinel = events
                .iter()
                .skip(before_proc_wait)
                .any(|ev| match &ev.kind {
                    EventKind::User { parts } => parts
                        .iter()
                        .filter_map(Part::as_text)
                        .any(|t| t.contains("SENTINEL_DEDUP_WAKE")),
                    _ => false,
                });
            Ok(saw_sentinel.then_some(events))
        },
    )
    .await?;
    let proc_marker = format!("[background process {proc_id} ");
    let saw_dup_wakeup = after_proc_wait
        .iter()
        .skip(before_proc_wait)
        .any(|ev| match &ev.kind {
            EventKind::User { parts } => parts
                .iter()
                .filter_map(Part::as_text)
                .any(|t| t.contains(&proc_marker)),
            _ => false,
        });
    assert!(
        !saw_dup_wakeup,
        "proc(wait_ms) observing exit must suppress duplicate notify_on_exit wakeup"
    );

    h.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn om_call_security_revokes_session_on_exit_and_kill_blocks_escapes_and_rate_limits()
-> TestResult {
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
    let proc_cap = encode_remote_capability_name(&ext_source, DEFAULT_WORKSPACE_GROUP, "proc");
    let bot =
        BotToolDriver::spawn(Arc::clone(&h.kernel), bundle.clone(), Arc::clone(&oracle)).await?;

    // 1. On Unix, verify child receives per-process `0600` UDS `OMACHINE_CALL_SOCKET` inside a
    //    `0700` directory, ZERO `OMACHINE_CALL_TOKEN` / `OMACHINE_CALL_URL` env vars, and that the
    //    socket is unlinked immediately once the child exits.
    #[cfg(unix)]
    {
        let inspect_cmd = r#"python3 - <<'PY'
import os, stat
sock = os.environ.get("OMACHINE_CALL_SOCKET", "")
tok = os.environ.get("OMACHINE_CALL_TOKEN", "")
url = os.environ.get("OMACHINE_CALL_URL", "")
assert sock, "missing OMACHINE_CALL_SOCKET"
assert not tok and not url, f"unexpected TCP env vars: tok={bool(tok)} url={bool(url)}"
sm = stat.S_IMODE(os.stat(sock).st_mode)
dm = stat.S_IMODE(os.stat(os.path.dirname(sock)).st_mode)
print(f"SOCK={sock}|MODE={sm:o}|DIRMODE={dm:o}")
PY"#;
        let leak_res = bot
            .call_text(&exec_cap, json!({ "cmd": inspect_cmd }))
            .await?;
        let line = leak_res
            .lines()
            .map(str::trim)
            .find(|line| line.starts_with("SOCK="))
            .ok_or_else(|| format!("missing SOCK= line in exec output: {leak_res}"))?;
        let parts: Vec<&str> = line.split('|').collect();
        let sock_path = parts[0].strip_prefix("SOCK=").ok_or("missing SOCK=")?;
        assert_eq!(parts.get(1).copied(), Some("MODE=600"), "line={line}");
        assert_eq!(parts.get(2).copied(), Some("DIRMODE=700"), "line={line}");
        assert!(
            !std::path::Path::new(sock_path).exists(),
            "per-process UDS socket '{sock_path}' must be unlinked immediately on child exit"
        );

        // Verify `proc(kill=true)` revokes the UDS bridge immediately BEFORE `kill_grace` expires
        // even if the child traps SIGTERM and tries to invoke `om-call` during shutdown.
        let trap_cmd = r"
trap 'om-call -o json craft query --index 99 > trap_call.log 2>&1; exit 0' TERM
echo READY
sleep 30
";
        let bg = bot
            .call_text(&exec_cap, json!({ "cmd": trap_cmd, "background": true }))
            .await?;
        let proc_id = bg
            .split_whitespace()
            .find_map(|tok| tok.strip_prefix("proc_id="))
            .ok_or_else(|| format!("missing proc_id in {bg}"))?
            .to_owned();
        if !bg.contains("READY") {
            wait_until(
                Duration::from_secs(10),
                "SIGTERM-trapping child to print READY",
                || async {
                    let out = bot
                        .call_text(&proc_cap, json!({ "id": &proc_id, "wait_ms": 1000 }))
                        .await?;
                    Ok(out.contains("READY").then_some(()))
                },
            )
            .await?;
        }
        let before_kill_calls = query_calls.load(Ordering::Relaxed);
        let _ = bot
            .call_text(&proc_cap, json!({ "id": &proc_id, "kill": true }))
            .await?;
        assert_eq!(
            query_calls.load(Ordering::Relaxed),
            before_kill_calls,
            "child trapping SIGTERM must not succeed in calling om-call after kill begins"
        );
    }

    // 2. Verify invalid flag, path traversal in `--blob-file`, `--save-blobs /` pre-validation
    //    (must reject BEFORE executing the capability), recursive workspace exec, and
    //    `om-call notify` burst rate limiting all fail cleanly with exit code 1 and `[code]`.
    let before_bad_save_calls = query_calls.load(Ordering::Relaxed);
    let guard_script = r#"
set +e
ERR_FLAG=$(om-call craft query --bogus-flag 1 2>&1)
RC_FLAG=$?
ERR_ESC=$(om-call craft design --name x --blob-file blueprint_blob=../../../etc/hosts 2>&1)
RC_ESC=$?
ERR_SAVE=$(om-call craft query --index 1 --save-blobs / 2>&1)
RC_SAVE=$?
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
echo "RC_SAVE=$RC_SAVE ERR_SAVE=$ERR_SAVE"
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
        guard_out.contains("RC_SAVE=1"),
        "expected --save-blobs / to fail with exit 1: {guard_out}"
    );
    assert_eq!(
        query_calls.load(Ordering::Relaxed),
        before_bad_save_calls,
        "--save-blobs / must reject before executing the target capability"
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
