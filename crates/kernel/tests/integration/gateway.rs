// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `Gateway` token plane authorization, anti-spoofing, idempotent `ClientFrame::Send`,
//! strict pin-before-append ordering, and proactive cross-channel `send`.

use std::sync::Arc;

use kernel::engine::{DataSession, Gateway, Priority, TokenPolicy};
use kernel::oracle::Oracle;
use kernel::store::{BlobStore, EventStore, StateStore};
use kernel::telemetry::Telemetry;
use kernel::{Clock, Kernel, KernelConfig, KernelError, StoreErrorKind};
use proto::event::{BlobData, Part, Source};
use proto::wire::{ClientFrame, ControlRequest, ServerFrame, StreamFrame};
use proto::{Bytes, SourceId};
use serde_json::json;

use crate::TestResult;
use crate::harness::{ScriptedStep, TestHarness, call_turn, drain_channel, text_turn};

async fn assert_gateway_auth_guards(
    h: &TestHarness,
    cli_session: &DataSession,
    cli_src: &Source,
    feishu_src: &Source,
) {
    assert!(matches!(
        h.kernel
            .gateway
            .connect_data("tok-feishu-data", cli_src.clone()),
        Err(KernelError::Unauthorized(_))
    ));
    assert!(matches!(
        h.kernel
            .gateway
            .handle_control(
                "tok-feishu-data",
                ControlRequest {
                    op: "status".to_owned(),
                    payload: json!({})
                }
            )
            .await,
        Err(KernelError::Unauthorized(_))
    ));
    let spoof = h
        .kernel
        .gateway
        .handle_client_frame(
            cli_session,
            ClientFrame::Send {
                idempotency_key: "spoof".to_owned(),
                parts: vec![Part::text("x")],
                source: feishu_src.clone(),
            },
        )
        .await;
    assert!(matches!(spoof, Err(KernelError::Unauthorized(_))));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auth_idempotency_pin_before_append_and_proactive_send() -> TestResult {
    let h = TestHarness::with_config(KernelConfig::default());
    let cli_id = SourceId::new("cli:mac")?;
    let feishu_id = SourceId::new("feishu:work")?;
    let cli_src = Source::new(cli_id.clone(), "cli");
    let feishu_src = Source::new(feishu_id.clone(), "im");

    h.kernel
        .gateway
        .set_token("tok-cli-full", TokenPolicy::full(cli_id));
    h.kernel
        .gateway
        .set_token("tok-feishu-data", TokenPolicy::data_only(feishu_id.clone()));

    let (cli_session, mut cli_rx) = h
        .kernel
        .gateway
        .connect_data("tok-cli-full", cli_src.clone())?;
    let (_feishu_session, mut feishu_rx) = h
        .kernel
        .gateway
        .connect_data("tok-feishu-data", feishu_src.clone())?;

    assert_gateway_auth_guards(&h, &cli_session, &cli_src, &feishu_src).await;

    let upload = |mime: &'static str, bytes: &'static [u8]| {
        let gw = &h.kernel.gateway;
        async move {
            gw.upload_blob(
                "tok-cli-full",
                BlobData::new(mime, None, Bytes::from_static(bytes)),
            )
            .await
        }
    };
    let user_img = upload("image/png", b"img-bytes-1").await?;
    let extra_img = upload("image/jpeg", b"img-bytes-2").await?;
    let report_pdf = upload("application/pdf", b"pdf-bytes").await?;

    let send_parts = vec![
        Part::blob(extra_img.clone(), "image/jpeg", None),
        Part::blob(user_img.clone(), "image/png", None),
        Part::blob(extra_img.clone(), "image/jpeg", None),
    ];
    for _ in 0..2 {
        h.kernel
            .gateway
            .handle_client_frame(
                &cli_session,
                ClientFrame::Send {
                    idempotency_key: "idem-attach-1".to_owned(),
                    parts: send_parts.clone(),
                    source: cli_src.clone(),
                },
            )
            .await?;
    }
    let mut expected_sorted = vec![user_img, extra_img];
    expected_sorted.sort();
    assert_eq!(h.blobs.pin_calls().first(), Some(&expected_sorted));
    assert!(!h.blobs.is_pinned(&report_pdf));
    assert_eq!(h.kernel.inbox.len(), 1);
    let acks: Vec<u64> = drain_channel(&mut cli_rx)
        .into_iter()
        .filter_map(|f| match f {
            ServerFrame::Ack { event_id, .. } => Some(event_id),
            _ => None,
        })
        .collect();
    assert_eq!(acks.len(), 2);
    assert_eq!(acks[0], acks[1]);

    for turn in [
        call_turn(
            "c_send",
            "send",
            json!({
                "target": feishu_src,
                "parts": [{ "type": "blob", "id": report_pdf, "mime": "application/pdf" }]
            }),
        ),
        text_turn("Delivered."),
    ] {
        h.oracle.push_step(
            "foreground",
            ScriptedStep::Immediate {
                text_chunks: Vec::new(),
                turn,
                output_tokens: 8,
            },
        );
    }

    h.kernel.step().await?;
    assert!(h.blobs.is_pinned(&report_pdf));
    assert!(drain_channel(&mut feishu_rx).iter().any(|f| matches!(
        f,
        ServerFrame::Event { event } if event.source.as_ref().map(|s| &s.id) == Some(&feishu_id)
    )));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn control_plane_returns_structured_error_codes_and_retryability() -> TestResult {
    let h = TestHarness::with_config(KernelConfig::default());
    let admin_id = SourceId::new("cli:admin")?;
    h.kernel
        .gateway
        .set_token("tok-admin", TokenPolicy::full(admin_id));

    let missing_job_resp = h
        .kernel
        .gateway
        .handle_control(
            "tok-admin",
            ControlRequest {
                op: "job.cancel".to_owned(),
                payload: json!({ "job_id": "job_999999" }),
            },
        )
        .await?;
    assert!(!missing_job_resp.ok);
    assert_eq!(missing_job_resp.payload["code"], json!("job_not_found"));
    assert_eq!(missing_job_resp.payload["retryable"], json!(false));
    assert!(
        missing_job_resp.payload["message"]
            .as_str()
            .is_some_and(|m| m.contains("job_999999"))
    );

    let bad_op_resp = h
        .kernel
        .gateway
        .handle_control(
            "tok-admin",
            ControlRequest {
                op: "unknown.op".to_owned(),
                payload: json!({}),
            },
        )
        .await?;
    assert!(!bad_op_resp.ok);
    assert_eq!(bad_op_resp.payload["code"], json!("invalid_argument"));
    assert_eq!(bad_op_resp.payload["retryable"], json!(false));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sha256_tokens_persist_without_plaintext_and_recover_across_restart() -> TestResult {
    let h = TestHarness::with_config(KernelConfig::default());
    let admin_id = SourceId::new("cli:admin")?;
    h.kernel
        .gateway
        .set_token("tok-admin", TokenPolicy::full(admin_id));

    // Official NIST FIPS 180-4 SHA-256 test vectors ("abc" and 448-bit multi-block message).
    for (id, raw, hex) in [
        (
            "nist-abc",
            "abc",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        ),
        (
            "nist-multiblock",
            "abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
        ),
    ] {
        let resp = h
            .kernel
            .gateway
            .handle_control(
                "tok-admin",
                ControlRequest {
                    op: "token.put".to_owned(),
                    payload: json!({
                        "id": id,
                        "sha256_hex": hex,
                        "policy": TokenPolicy::data_only(SourceId::new(format!("src:{id}"))?),
                    }),
                },
            )
            .await?;
        assert!(resp.ok);
        assert_eq!(
            h.kernel.gateway.authenticate(raw)?.source_id.as_str(),
            format!("src:{id}")
        );
    }

    let secret = "super-secret-bearer-777";
    let put_resp = h
        .kernel
        .gateway
        .handle_control(
            "tok-admin",
            ControlRequest {
                op: "token.put".to_owned(),
                payload: json!({
                    "id": "bot-feishu",
                    "token": secret,
                    "policy": TokenPolicy::data_only(SourceId::new("feishu:bot")?),
                }),
            },
        )
        .await?;
    assert!(put_resp.ok);

    let stored = h
        .state
        .get(&format!("{}bot-feishu", Gateway::TOKEN_STATE_PREFIX))
        .await?;
    let stored_dump = serde_json::to_string(&stored)?;
    assert!(!stored_dump.contains(secret));
    assert!(!format!("{:?}", h.kernel.gateway).contains(secret));

    let restarted = Kernel::with_clock(
        KernelConfig::default(),
        Arc::clone(&h.clock) as Arc<dyn Clock>,
        Arc::clone(&h.events) as Arc<dyn EventStore>,
        Arc::clone(&h.state) as Arc<dyn StateStore>,
        Arc::clone(&h.blobs) as Arc<dyn BlobStore>,
        Arc::clone(&h.oracle) as Arc<dyn Oracle>,
        Arc::clone(&h.telemetry) as Arc<dyn Telemetry>,
        Vec::new(),
    );
    restarted.recover().await?;
    assert_eq!(
        restarted.gateway.authenticate(secret)?.source_id.as_str(),
        "feishu:bot"
    );

    let rev = h
        .kernel
        .gateway
        .handle_control(
            "tok-admin",
            ControlRequest {
                op: "token.revoke".to_owned(),
                payload: json!({ "id": "bot-feishu" }),
            },
        )
        .await?;
    assert_eq!(rev.payload["revoked"], json!(true));
    assert!(matches!(
        h.kernel.gateway.authenticate(secret),
        Err(KernelError::Unauthorized(_))
    ));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reserved_headroom_preserves_ack_event_and_end_under_stream_flood() -> TestResult {
    let cfg = KernelConfig {
        session_buffer_capacity: 2,
        max_interrupt_queue_depth: 2,
        ..KernelConfig::default()
    };
    let h = TestHarness::with_config(cfg);
    let cli_id = SourceId::new("cli:flood")?;
    let cli_src = Source::new(cli_id.clone(), "cli");
    h.kernel
        .gateway
        .set_token("tok-cli", TokenPolicy::full(cli_id));
    let (cli_session, mut cli_rx) = h.kernel.gateway.connect_data("tok-cli", cli_src.clone())?;

    let chunks: Vec<String> = (0..12).map(|i| format!("chunk_{i}")).collect();
    h.oracle.push_step(
        "foreground",
        ScriptedStep::Immediate {
            text_chunks: chunks,
            turn: text_turn("final_authoritative_reply"),
            output_tokens: 20,
        },
    );

    h.kernel
        .gateway
        .handle_client_frame(
            &cli_session,
            ClientFrame::Send {
                idempotency_key: "flood-1".to_owned(),
                parts: vec![Part::text("go")],
                source: cli_src.clone(),
            },
        )
        .await?;
    let committed = h.kernel.step().await?.ok_or("expected committed event")?;
    assert!(h.kernel.metrics.snapshot().dropped_stream_frames_total >= 10);

    let frames = drain_channel(&mut cli_rx);
    assert!(frames.iter().any(|f| matches!(f, ServerFrame::Ack { .. })));
    assert!(frames.iter().any(|f| matches!(
        f,
        ServerFrame::Event { event } if event.id == committed.id
    )));
    assert!(frames.iter().any(|f| matches!(
        f,
        ServerFrame::Stream {
            frame: StreamFrame::End { event_id: Some(id) },
            ..
        } if *id == committed.id
    )));

    // Queue saturation check (`max_interrupt_queue_depth == 2`).
    for idx in 0..2 {
        h.kernel
            .gateway
            .submit_trigger(
                Priority::Low,
                cli_src.clone(),
                vec![Part::text(format!("q{idx}"))],
                None,
            )
            .await?;
    }
    let overflow_res = h
        .kernel
        .gateway
        .submit_trigger(Priority::Low, cli_src, vec![Part::text("q_over")], None)
        .await;
    assert!(matches!(
        overflow_res,
        Err(KernelError::Store {
            kind: StoreErrorKind::Unavailable,
            ..
        })
    ));
    Ok(())
}
