// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for the `om-call` length-prefixed framing codec, auth-first stack handshake,
//! atomic helper binary materialization, and full CLI ergonomics (`-o json`, `@file.json`,
//! compact `x,y,z` coordinates, recursive `anyOf`/`oneOf`, non-eager `-h`/`--schema`,
//! `om-call <group>`, kebab -> snake/camelCase, `--blob-file` metadata, and single-connection
//! `List` + `Invoke` reuse).

use std::io::Cursor;
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use om_ext_workspace::call_bridge::{
    BridgeBlobFileArg, BridgeCapabilityItem, BridgeInvokeRequest, BridgeInvokeResponse,
    BridgeListResponse, BridgeRequest, BridgeResponse, MAX_REQUEST_FRAME_BYTES,
    SESSION_TOKEN_HEX_LEN, materialize_om_call_bin, read_frame_async, read_frame_sync,
    read_stack_auth_token, write_frame_async, write_frame_sync,
};
use om_ext_workspace::call_cli::run_with_io;
use om_ext_workspace::env::OmCallEndpoint;
use proto::BotId;
use proto::capability::InvocationSurface;
use proto::event::Part;
use serde_json::{Value, json};
use tempfile::tempdir;

type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

#[test]
fn frame_codec_sync_roundtrip_and_bounds() -> TestResult {
    let mut buf = Vec::new();
    write_frame_sync(&mut buf, b"{\"op\":\"list\"}")?;
    let mut reader = Cursor::new(&buf);
    let decoded = read_frame_sync(&mut reader, MAX_REQUEST_FRAME_BYTES)?;
    assert_eq!(decoded, b"{\"op\":\"list\"}");

    // Reject zero-length frame.
    let mut zero = Cursor::new([0_u8, 0, 0, 0]);
    assert!(read_frame_sync(&mut zero, 1024).is_err());

    // Reject oversized length header without allocating payload.
    let mut huge = Cursor::new(u32::MAX.to_be_bytes());
    assert!(read_frame_sync(&mut huge, 1024).is_err());
    Ok(())
}

#[tokio::test]
async fn frame_codec_async_and_stack_auth_handshake() -> TestResult {
    let mut buf = Vec::new();
    write_frame_async(&mut buf, b"hello").await?;
    let mut slice = &buf[..];
    assert_eq!(
        read_frame_async(&mut slice, 64).await?,
        Some(b"hello".to_vec())
    );
    assert_eq!(read_frame_async(&mut slice, 64).await?, None);

    let valid_token = "a".repeat(SESSION_TOKEN_HEX_LEN);
    let mut ok_reader = valid_token.as_bytes();
    assert_eq!(
        read_stack_auth_token(&mut ok_reader)
            .await
            .map_err(|e| format!("{}: {}", e.code, e.message))?,
        valid_token
    );

    let bad_token = "z".repeat(SESSION_TOKEN_HEX_LEN);
    let mut bad_reader = bad_token.as_bytes();
    let Err(err) = read_stack_auth_token(&mut bad_reader).await else {
        return Err("expected unauthorized error for non-hex token".into());
    };
    assert_eq!(err.code, "unauthorized");

    let short = b"deadbeef";
    let mut short_reader = &short[..];
    let Err(err) = read_stack_auth_token(&mut short_reader).await else {
        return Err("expected unauthorized error for short token".into());
    };
    assert_eq!(err.code, "unauthorized");
    Ok(())
}

#[test]
fn materialize_om_call_bin_creates_private_dir_atomically_and_is_idempotent() -> TestResult {
    let tmp = tempdir()?;
    let src = tmp.path().join("fake-oms-ext-workspace");
    std::fs::write(&src, b"#!/bin/sh\necho ok\n")?;
    let bin_dir = tmp.path().join("spool").join(".bin");

    let first = materialize_om_call_bin(&bin_dir, &src)?;
    assert!(first.bin_path.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&first.bin_dir)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "bin_dir must be private 0700");
    }

    // Re-materializing must succeed cleanly and leave zero stray `.tmp` / `.link` files.
    let second = materialize_om_call_bin(&bin_dir, &src)?;
    assert_eq!(first.bin_path, second.bin_path);
    let entries: Vec<String> = std::fs::read_dir(&bin_dir)?
        .filter_map(|e| e.ok().map(|d| d.file_name().to_string_lossy().into_owned()))
        .collect();
    assert_eq!(
        entries.len(),
        1,
        "unexpected stray files in bin_dir: {entries:?}"
    );
    Ok(())
}

#[cfg(unix)]
struct MockBridgeServer {
    endpoint: OmCallEndpoint,
    captured_invokes: Arc<Mutex<Vec<BridgeInvokeRequest>>>,
    accepted_connections: Arc<AtomicUsize>,
    _tmp: tempfile::TempDir,
}

#[cfg(unix)]
impl MockBridgeServer {
    fn start(
        capabilities: Vec<BridgeCapabilityItem>,
    ) -> std::result::Result<Self, Box<dyn std::error::Error>> {
        use std::os::unix::net::UnixListener;

        let tmp = tempdir()?;
        let sock_path = tmp.path().join("mock.s");
        let listener = UnixListener::bind(&sock_path)?;
        let captured_invokes = Arc::new(Mutex::new(Vec::new()));
        let accepted_connections = Arc::new(AtomicUsize::new(0));
        let cap_clone = Arc::clone(&captured_invokes);
        let conn_clone = Arc::clone(&accepted_connections);

        let mock_bot_id = BotId::new("bot-test")?;
        std::thread::spawn(move || {
            for stream_res in listener.incoming() {
                let Ok(mut stream) = stream_res else {
                    break;
                };
                conn_clone.fetch_add(1, Ordering::Relaxed);
                while let Ok(frame) = read_frame_sync(&mut stream, MAX_REQUEST_FRAME_BYTES) {
                    let Ok(req) = serde_json::from_slice::<BridgeRequest>(&frame) else {
                        break;
                    };
                    let resp = match req {
                        BridgeRequest::List { .. } => BridgeResponse::List(BridgeListResponse {
                            bot_id: mock_bot_id.clone(),
                            capabilities: capabilities.clone(),
                        }),
                        BridgeRequest::Invoke(inv) => {
                            let echo = json!({
                                "capability": inv.capability,
                                "args": inv.args,
                                "blob_files": inv.blob_files,
                                "save_blobs_dir": inv.save_blobs_dir,
                            });
                            if let Ok(mut guard) = cap_clone.lock() {
                                guard.push(inv);
                            }
                            BridgeResponse::Invoke(BridgeInvokeResponse {
                                parts: vec![Part::text(echo.to_string())],
                                is_error: false,
                                saved_blobs: Vec::new(),
                            })
                        }
                        BridgeRequest::Notify(_) => BridgeResponse::Notify(
                            om_ext_workspace::call_bridge::BridgeNotifyResponse { delivered: true },
                        ),
                    };
                    let Ok(payload) = serde_json::to_vec(&resp) else {
                        break;
                    };
                    if write_frame_sync(&mut stream, &payload).is_err() {
                        break;
                    }
                }
            }
        });

        Ok(Self {
            endpoint: OmCallEndpoint::UnixSocket(sock_path),
            captured_invokes,
            accepted_connections,
            _tmp: tmp,
        })
    }

    fn run(
        &self,
        cli_tokens: &[&str],
        cwd: &std::path::Path,
        stdin_text: &str,
    ) -> (ExitCode, String, String) {
        let owned_args: Vec<String> = cli_tokens.iter().map(|s| (*s).to_owned()).collect();
        let mut stdin = Cursor::new(stdin_text.as_bytes());
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = run_with_io(
            &owned_args,
            Some(&self.endpoint),
            Some(cwd),
            &mut stdin,
            &mut stdout,
            &mut stderr,
        );
        (
            code,
            String::from_utf8_lossy(&stdout).into_owned(),
            String::from_utf8_lossy(&stderr).into_owned(),
        )
    }
}

#[cfg(unix)]
fn sample_capabilities() -> Vec<BridgeCapabilityItem> {
    vec![
        BridgeCapabilityItem {
            name: "ext_embodied_b_minecraft__query".to_owned(),
            group: "ext_embodied_b_minecraft".to_owned(),
            alias: Some("minecraft".to_owned()),
            raw_name: "query".to_owned(),
            command: "minecraft query".to_owned(),
            surface: InvocationSurface::Direct,
            description: "Query world state and voxel volumes".to_owned(),
            params_schema: json!({
                "type": "object",
                "required": ["kind"],
                "properties": {
                    "kind": { "type": "string" },
                    "center": {
                        "type": "object",
                        "required": ["x", "y", "z"],
                        "properties": {
                            "x": { "type": "integer" },
                            "y": { "type": "integer" },
                            "z": { "type": "integer" }
                        }
                    },
                    "radius": {
                        "anyOf": [{ "type": "integer" }, { "type": "null" }]
                    },
                    "dry_run": { "type": "boolean" },
                    "maxBlocks": { "type": "integer" },
                    "output": { "type": "string", "description": "Tool-owned output param" },
                    "spec": { "type": "object" },
                    "text": { "type": "string" },
                    "blueprint_blob": { "type": "string" }
                },
                "additionalProperties": false
            }),
        },
        BridgeCapabilityItem {
            name: "ext_embodied_b_minecraft__design_blueprint".to_owned(),
            group: "ext_embodied_b_minecraft".to_owned(),
            alias: Some("minecraft".to_owned()),
            raw_name: "design_blueprint".to_owned(),
            command: "minecraft design_blueprint".to_owned(),
            surface: InvocationSurface::CliOnly,
            description: "Compile and preview blueprint".to_owned(),
            params_schema: json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string" }
                }
            }),
        },
    ]
}

#[cfg(unix)]
#[test]
fn om_call_cli_ergonomics_single_conn_coords_files_and_non_eager_help() -> TestResult {
    let srv = MockBridgeServer::start(sample_capabilities())?;
    let work = tempdir()?;
    std::fs::write(
        work.path().join("spec.json"),
        r#"{"floors":2,"roof":"gable"}"#,
    )?;
    std::fs::write(
        work.path().join("full.json"),
        r#"{"kind":"volume","center":{"x":1,"y":2,"z":3},"dry_run":true}"#,
    )?;

    // 1. Group-level listing: `om-call minecraft` lists both commands in the group.
    let (code, out, err) = srv.run(&["minecraft"], work.path(), "");
    assert_eq!(code, ExitCode::SUCCESS, "stderr={err}");
    assert!(
        out.contains("minecraft query") && out.contains("minecraft design_blueprint"),
        "out={out}"
    );

    // 2. Single-connection reuse, compact negative x,y,z coord, recursive anyOf nullable integer,
    //    kebab->snake_case + kebab->camelCase, @file.json on object flag, non-eager `-h` as value,
    //    tool-owned `--output` NOT shadowed by leading `-o json`, and `--blob-file` mime/name!
    let conns_before = srv.accepted_connections.load(Ordering::Relaxed);
    let (code, out, err) = srv.run(
        &[
            "-o",
            "json",
            "minecraft",
            "query",
            "--kind",
            "volume",
            "--center",
            "-10,64,-20",
            "--radius",
            "12",
            "--dry-run",
            "--max-blocks",
            "500",
            "--output",
            "tool-owned-val",
            "--spec",
            "@spec.json",
            "--text",
            "-h",
            "--blob-file",
            "blueprint_blob=full.json;mime=application/json;name=plan.json",
        ],
        work.path(),
        "",
    );
    assert_eq!(code, ExitCode::SUCCESS, "stderr={err}");
    let conns_after = srv.accepted_connections.load(Ordering::Relaxed);
    assert_eq!(
        conns_after - conns_before,
        1,
        "List + Invoke must reuse a single bridge connection"
    );

    let env: Value = serde_json::from_str(&out)?;
    assert_eq!(env["ok"], true);
    assert_eq!(env["capability"], "ext_embodied_b_minecraft__query");
    let echoed = &env["data"]["args"];
    assert_eq!(echoed["kind"], "volume");
    assert_eq!(echoed["center"], json!({"x": -10, "y": 64, "z": -20}));
    assert_eq!(echoed["radius"], 12);
    assert_eq!(echoed["dry_run"], true);
    assert_eq!(echoed["maxBlocks"], 500);
    assert_eq!(echoed["output"], "tool-owned-val");
    assert_eq!(echoed["spec"], json!({"floors": 2, "roof": "gable"}));
    assert_eq!(echoed["text"], "-h");

    let invokes = srv
        .captured_invokes
        .lock()
        .map_err(|_| "captured_invokes mutex poisoned")?;
    let last = invokes.last().ok_or("missing captured invoke")?;
    assert_eq!(
        last.blob_files,
        vec![BridgeBlobFileArg {
            field: "blueprint_blob".to_owned(),
            path: work.path().join("full.json").to_string_lossy().into_owned(),
            as_array: false,
            mime: Some("application/json".to_owned()),
            name: Some("plan.json".to_owned()),
        }]
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn om_call_cli_json_file_stdin_and_error_envelopes() -> TestResult {
    let srv = MockBridgeServer::start(sample_capabilities())?;
    let work = tempdir()?;
    std::fs::write(
        work.path().join("full.json"),
        r#"{"kind":"volume","center":{"x":1,"y":2,"z":3},"dry_run":true}"#,
    )?;

    // 1. `--json @full.json` + trailing `-o json` works cleanly.
    let (code, out, err) = srv.run(
        &["minecraft", "query", "--json", "@full.json", "-o", "json"],
        work.path(),
        "",
    );
    assert_eq!(code, ExitCode::SUCCESS, "stderr={err}");
    let env: Value = serde_json::from_str(&out)?;
    assert_eq!(
        env["data"]["args"]["center"],
        json!({"x": 1, "y": 2, "z": 3})
    );
    assert_eq!(env["data"]["args"]["dry_run"], true);

    // 2. `--json -` reads JSON object from stdin.
    let (code, out, err) = srv.run(
        &["-o", "json", "minecraft", "query", "--json", "-"],
        work.path(),
        r#"{"kind":"inventory","dry_run":false}"#,
    );
    assert_eq!(code, ExitCode::SUCCESS, "stderr={err}");
    let env: Value = serde_json::from_str(&out)?;
    assert_eq!(env["data"]["args"]["kind"], "inventory");

    // 3. Errors in `-o json` mode emit structured JSON error envelope on stderr.
    let (code, _out, err) = srv.run(
        &["-o", "json", "minecraft", "query", "--unknown-flag", "1"],
        work.path(),
        "",
    );
    assert_eq!(code, ExitCode::FAILURE);
    let err_env: Value = serde_json::from_str(&err)?;
    assert_eq!(err_env["ok"], false);
    assert_eq!(err_env["error"]["code"], "invalid_arguments");
    Ok(())
}

#[cfg(unix)]
#[test]
#[allow(clippy::too_many_lines)]
fn om_call_cli_buffers_stdin_before_opening_bridge_connection() -> TestResult {
    use std::io::Read;
    use std::os::unix::net::UnixListener;

    struct TrackingStdin {
        payload: Cursor<Vec<u8>>,
        accepted_conns: Arc<AtomicUsize>,
        conns_seen_during_read: Arc<AtomicUsize>,
    }

    impl Read for TrackingStdin {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.conns_seen_during_read
                .store(self.accepted_conns.load(Ordering::SeqCst), Ordering::SeqCst);
            self.payload.read(buf)
        }
    }

    let tmp = tempdir()?;
    let sock_path = tmp.path().join("short_timeout.s");
    let listener = UnixListener::bind(&sock_path)?;
    let accepted_conns = Arc::new(AtomicUsize::new(0));
    let conns_clone = Arc::clone(&accepted_conns);
    let caps = sample_capabilities();
    let mock_bot_id = BotId::new("bot-test")?;

    std::thread::spawn(move || {
        for stream_res in listener.incoming() {
            let Ok(mut stream) = stream_res else {
                break;
            };
            conns_clone.fetch_add(1, Ordering::SeqCst);
            while let Ok(frame) = read_frame_sync(&mut stream, MAX_REQUEST_FRAME_BYTES) {
                let Ok(req) = serde_json::from_slice::<BridgeRequest>(&frame) else {
                    break;
                };
                let resp = match req {
                    BridgeRequest::List { .. } => BridgeResponse::List(BridgeListResponse {
                        bot_id: mock_bot_id.clone(),
                        capabilities: caps.clone(),
                    }),
                    BridgeRequest::Invoke(inv) => BridgeResponse::Invoke(BridgeInvokeResponse {
                        parts: vec![Part::text(json!({ "args": inv.args }).to_string())],
                        is_error: false,
                        saved_blobs: Vec::new(),
                    }),
                    BridgeRequest::Notify(_) => BridgeResponse::Notify(
                        om_ext_workspace::call_bridge::BridgeNotifyResponse { delivered: true },
                    ),
                };
                let Ok(payload) = serde_json::to_vec(&resp) else {
                    break;
                };
                if write_frame_sync(&mut stream, &payload).is_err() {
                    break;
                }
            }
        }
    });

    let endpoint = OmCallEndpoint::UnixSocket(sock_path);
    for cli_args in [
        vec![
            "-o".to_owned(),
            "json".to_owned(),
            "minecraft".to_owned(),
            "query".to_owned(),
            "--stdin".to_owned(),
        ],
        vec![
            "-o".to_owned(),
            "json".to_owned(),
            "minecraft".to_owned(),
            "query".to_owned(),
            "--json".to_owned(),
            "-".to_owned(),
        ],
    ] {
        let conns_before = accepted_conns.load(Ordering::SeqCst);
        let seen_during_read = Arc::new(AtomicUsize::new(usize::MAX));
        let mut stdin = TrackingStdin {
            payload: Cursor::new(br#"{"kind":"inventory","dry_run":false}"#.to_vec()),
            accepted_conns: Arc::clone(&accepted_conns),
            conns_seen_during_read: Arc::clone(&seen_during_read),
        };
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = run_with_io(
            &cli_args,
            Some(&endpoint),
            Some(tmp.path()),
            &mut stdin,
            &mut stdout,
            &mut stderr,
        );
        let out = String::from_utf8_lossy(&stdout);
        let err = String::from_utf8_lossy(&stderr);
        assert_eq!(code, ExitCode::SUCCESS, "args={cli_args:?} stderr={err}");
        assert_eq!(
            seen_during_read.load(Ordering::SeqCst),
            conns_before,
            "stdin must finish buffering before opening bridge UDS connection"
        );
        let env: Value = serde_json::from_str(&out)?;
        assert_eq!(env["data"]["args"]["kind"], "inventory");
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn om_call_cli_no_prefix_preserves_real_properties_and_negates_only_missing_booleans() -> TestResult
{
    let caps = vec![BridgeCapabilityItem {
        name: "ext_net_tools__fetch".to_owned(),
        group: "ext_net_tools".to_owned(),
        alias: Some("net".to_owned()),
        raw_name: "fetch".to_owned(),
        command: "net fetch".to_owned(),
        surface: InvocationSurface::Direct,
        description: "Fetch resource with proxy and boolean flags".to_owned(),
        params_schema: json!({
            "type": "object",
            "properties": {
                "no_proxy": { "type": "string", "description": "Comma-separated bypass hosts" },
                "no_color": { "type": "boolean", "description": "Explicitly disable ANSI colors" },
                "color": { "type": "boolean", "description": "Enable ANSI colors" },
                "dry_run": { "type": "boolean", "description": "Preview without side effects" },
                "proxy": { "type": "string", "description": "Upstream HTTP proxy" }
            },
            "additionalProperties": false
        }),
    }];
    let srv = MockBridgeServer::start(caps)?;
    let work = tempdir()?;

    // Real `no_proxy` string property takes its value; real `no_color` bool sets `no_color=true`
    // without toggling `color`; missing `no_dry_run` negates boolean `dry_run=false`.
    let (code, out, err) = srv.run(
        &[
            "-o",
            "json",
            "net",
            "fetch",
            "--no-proxy",
            "localhost,127.0.0.1",
            "--no-color",
            "--no-dry-run",
        ],
        work.path(),
        "",
    );
    assert_eq!(code, ExitCode::SUCCESS, "stderr={err}");
    let env: Value = serde_json::from_str(&out)?;
    let echoed = &env["data"]["args"];
    assert_eq!(echoed["no_proxy"], "localhost,127.0.0.1");
    assert_eq!(echoed["no_color"], true);
    assert!(echoed.get("color").is_none());
    assert_eq!(echoed["dry_run"], false);

    // Unknown `--no-foo` where `foo` is not a boolean property must fail as invalid_arguments.
    let (code, _out, err) = srv.run(&["-o", "json", "net", "fetch", "--no-foo"], work.path(), "");
    assert_eq!(code, ExitCode::FAILURE);
    let err_env: Value = serde_json::from_str(&err)?;
    assert_eq!(err_env["error"]["code"], "invalid_arguments");
    Ok(())
}

#[cfg(unix)]
#[test]
fn om_call_cli_parses_mixed_string_object_unions_and_renders_all_union_variants_in_help()
-> TestResult {
    let caps = vec![BridgeCapabilityItem {
        name: "ext_mcp_notion__notion-create-pages".to_owned(),
        group: "ext_mcp_notion".to_owned(),
        alias: Some("notion".to_owned()),
        raw_name: "notion-create-pages".to_owned(),
        command: "notion notion-create-pages".to_owned(),
        surface: InvocationSurface::Direct,
        description: "Create one or more Notion pages".to_owned(),
        params_schema: json!({
            "type": "object",
            "required": ["parent"],
            "properties": {
                "parent": {
                    "description": "Parent destination",
                    "anyOf": [
                        { "type": "string", "enum": ["memory"] },
                        {
                            "type": "object",
                            "properties": {
                                "type": { "type": "string", "enum": ["page_id"] },
                                "page_id": { "type": "string" }
                            },
                            "required": ["page_id"]
                        },
                        {
                            "type": "object",
                            "properties": {
                                "type": { "type": "string", "enum": ["data_source_id"] },
                                "data_source_id": { "type": "string" }
                            },
                            "required": ["data_source_id"]
                        }
                    ]
                }
            }
        }),
    }];
    let srv = MockBridgeServer::start(caps)?;
    let work = tempdir()?;

    // 1. `--help` renders all union branches (not just the first object branch!).
    let (code, help_out, help_err) = srv.run(
        &["notion", "notion-create-pages", "--help"],
        work.path(),
        "",
    );
    assert_eq!(code, ExitCode::SUCCESS, "stderr={help_err}");
    assert!(
        help_out.contains("string|{page_id,type}|{data_source_id,type}"),
        "expected full union type summary in --help, got:\n{help_out}"
    );
    assert!(
        help_out.contains("[values: memory]"),
        "expected literal enum value in --help, got:\n{help_out}"
    );

    // 2. String branch `--parent memory` stays a JSON string.
    let (code, out_str, err_str) = srv.run(
        &[
            "-o",
            "json",
            "notion",
            "notion-create-pages",
            "--parent",
            "memory",
        ],
        work.path(),
        "",
    );
    assert_eq!(code, ExitCode::SUCCESS, "stderr={err_str}");
    let env_str: Value = serde_json::from_str(&out_str)?;
    assert_eq!(env_str["data"]["args"]["parent"], "memory");

    // 3. Object branch `--parent '{"type":"data_source_id","data_source_id":"ds_1"}'` parses as a
    //    JSON object even though the union also allows strings!
    let (code, out_obj, err_obj) = srv.run(
        &[
            "-o",
            "json",
            "notion",
            "notion-create-pages",
            "--parent",
            r#"{"type":"data_source_id","data_source_id":"ds_1"}"#,
        ],
        work.path(),
        "",
    );
    assert_eq!(code, ExitCode::SUCCESS, "stderr={err_obj}");
    let env_obj: Value = serde_json::from_str(&out_obj)?;
    assert_eq!(
        env_obj["data"]["args"]["parent"],
        json!({ "type": "data_source_id", "data_source_id": "ds_1" })
    );
    Ok(())
}
